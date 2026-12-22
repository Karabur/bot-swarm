//! Composable Multi-Source Project Context Connectors & `ProjectContextManager` (`T4.4`–`T4.6`).

pub mod google_drive;
pub mod linear;
pub mod local_dir;
pub mod ssh_dir;

pub use google_drive::GoogleDriveConnector;
pub use linear::LinearConnector;
pub use local_dir::LocalDirConnector;
pub use ssh_dir::{
    MockSshTransport, OpenSshCliTransport, SshDirConnector, SshTarget, SshTransport,
};

use bs_proto::{PolicyAction, PolicyCheckContext, PolicyDecision, PolicyGate, ProjectId};
use bs_storage::{ConfigTrustVerifier, StorageDb};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use thiserror::Error;

/// Default maximum bytes read from a single context item (`2 MB`).
pub const MAX_CONTEXT_ITEM_BYTES: usize = 2 * 1024 * 1024;

/// Boxed `Send` future returned by [`ContextConnector`] methods.
pub type ContextBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Error type returned by [`ContextConnector`]s and [`ProjectContextManager`].
#[derive(Debug, Error)]
pub enum ContextError {
    /// Caller attempted to traverse or symlink-escape outside the configured mount root.
    #[error("path traversal denied outside mount root: {path}")]
    PathTraversalDenied { path: String },

    /// Requested mount ID does not exist in the project.
    #[error("context mount not found: {0}")]
    MountNotFound(String),

    /// Write requested against a read-only mount.
    #[error("context mount `{0}` is read-only")]
    NotWritable(String),

    /// `project.toml` is not trusted (`SEC-S2`).
    #[error("untrusted project config `{path}`; mounts disabled until approved")]
    UntrustedConfig { path: String },

    /// PolicyGate denied the context access request (`SEC-U4`).
    #[error("policy denied context access: {reason}")]
    PolicyDenied { reason: String },

    /// PolicyGate requires interactive approval before accessing this mount.
    #[error("policy requires approval for context access: {prompt}")]
    PolicyRequiresApproval { prompt: String },

    /// SSH host key verification failed or mismatched `known_hosts`/pin.
    #[error("SSH host key verification failed for `{host}`: {reason}")]
    HostKeyMismatch { host: String, reason: String },

    /// Remote command or path rejected for security containment.
    #[error("remote command/path rejected: {reason}")]
    RemoteCommandRejected { reason: String },

    /// Vault secret/lease/HTTP error.
    #[error("vault error: {0}")]
    Vault(#[from] bs_vault::VaultError),

    /// Storage error.
    #[error("storage error: {0}")]
    Storage(#[from] bs_storage::StorageError),

    /// Filesystem I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Upstream HTTP API returned an error response.
    #[error("HTTP context API error: {0}")]
    Http(String),

    /// JSON parse/serialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// Invalid caller argument or URI.
    #[error("invalid context argument: {0}")]
    InvalidArgument(String),

    /// The mount's credential or connection could not be prepared (for example the vault
    /// secret is missing or may not be sent to this host). The text is for the user.
    #[error("context mount unavailable: {0}")]
    Unavailable(String),

    /// Blocking task join failure.
    #[error("blocking task join error: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),
}

/// Summary metadata describing a context mount in system preambles (`context.list_mounts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMountSummary {
    pub mount_id: String,
    pub kind: String,
    pub label: String,
    pub writable: bool,
    pub details: String,
}

/// Directory or remote item metadata returned by [`ContextConnector::list_items`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItemMeta {
    pub uri: String,
    pub name: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    pub modified_ms: Option<i64>,
}

/// Search hit returned by [`ContextConnector::search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSearchHit {
    pub uri: String,
    pub title: String,
    pub snippet: String,
    pub score: usize,
}

/// Full or bounded text content returned by [`ContextConnector::read_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItemContent {
    pub uri: String,
    pub mime_type: String,
    pub content: String,
    pub truncated: bool,
}

/// Bounded raw file bytes returned by [`ContextConnector::read_raw_bytes`] for local binary
/// or image previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRawBytes {
    pub bytes: Vec<u8>,
    pub total_size: u64,
    pub mime_type: String,
    pub uri: String,
}

/// Counters summarizing a [`ContextConnector::sync_cache_mirror`] execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStats {
    pub synced_files: usize,
    pub skipped_files: usize,
    pub deleted_files: usize,
}

/// Object-safe async trait implemented by every Project context source (`T4.4`–`T4.6`).
pub trait ContextConnector: Send + Sync {
    /// Stable identifier of this mount within its Project.
    fn mount_id(&self) -> &str;
    /// Connector kind slug (`local_dir`, `ssh_dir`, `google_drive`, `linear`, `plugin`).
    fn kind(&self) -> &str;
    /// Short summary rendered into Bot system preambles.
    fn describe_for_preamble(&self) -> ContextMountSummary;
    /// Lists items under `subpath` (or the mount root if `None`).
    fn list_items<'a>(
        &'a self,
        subpath: Option<&'a str>,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextItemMeta>, ContextError>>;
    /// Searches items matching `query` up to `limit` hits.
    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> ContextBoxFuture<'a, Result<Vec<ContextSearchHit>, ContextError>>;
    /// Reads the content of `item_uri` (capped safely).
    fn read_item<'a>(
        &'a self,
        item_uri: &'a str,
    ) -> ContextBoxFuture<'a, Result<ContextItemContent, ContextError>>;
    /// Reads bounded raw bytes, total file size, and guessed MIME type for local binary/image
    /// previews. Connectors that only expose text return `Ok(None)`.
    fn read_raw_bytes<'a>(
        &'a self,
        _item_uri: &'a str,
        _max_bytes: usize,
    ) -> ContextBoxFuture<'a, Result<Option<ContextRawBytes>, ContextError>> {
        Box::pin(async move { Ok(None) })
    }
    /// Writes a Markdown note to a writable mount or Project context directory.
    fn write_note<'a>(
        &'a self,
        rel_path: &'a str,
        markdown: &'a str,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>>;
    /// Deletes one note file from a writable mount. Returns the URI of the deleted note.
    /// Mounts that cannot be written refuse it.
    fn delete_note<'a>(
        &'a self,
        _rel_path: &'a str,
    ) -> ContextBoxFuture<'a, Result<String, ContextError>> {
        let mount = self.mount_id().to_owned();
        Box::pin(async move { Err(ContextError::NotWritable(mount)) })
    }
    /// Synchronizes remote items into `cache_dir` when mirror caching is enabled.
    fn sync_cache_mirror<'a>(
        &'a self,
        cache_dir: &'a Path,
    ) -> ContextBoxFuture<'a, Result<SyncStats, ContextError>>;
}

struct ManagedProjectContext {
    notes_connector: Arc<LocalDirConnector>,
    connectors: Vec<Arc<dyn ContextConnector>>,
}

/// Manages trusted Project context mounts and enforces `PolicyGate::check(ContextAccess)`
/// on every list, search, read, write, and mirror sync (`SEC-U4`, `SEC-S2`).
pub struct ProjectContextManager {
    db: StorageDb,
    policy_gate: Arc<dyn PolicyGate>,
    projects: RwLock<HashMap<ProjectId, ManagedProjectContext>>,
}

impl std::fmt::Debug for ProjectContextManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectContextManager")
            .finish_non_exhaustive()
    }
}

impl ProjectContextManager {
    /// Creates a [`ProjectContextManager`] backed by `db` and `policy_gate`.
    pub fn new(db: StorageDb, policy_gate: Arc<dyn PolicyGate>) -> Self {
        Self {
            db,
            policy_gate,
            projects: RwLock::new(HashMap::new()),
        }
    }

    /// Verifies `project.toml` via [`ConfigTrustVerifier`] (`SEC-S2`) before registering mounts.
    pub async fn register_project_from_disk(
        &self,
        project_id: ProjectId,
        project_toml_path: &Path,
        project_anchor_dir: PathBuf,
        connectors: Vec<Arc<dyn ContextConnector>>,
    ) -> Result<(), ContextError> {
        let status = ConfigTrustVerifier::verify_file(&self.db, project_toml_path).await?;
        if !status.is_trusted() {
            return Err(ContextError::UntrustedConfig {
                path: project_toml_path.display().to_string(),
            });
        }
        self.register_trusted_project(project_id, project_anchor_dir, connectors)
            .await
    }

    /// Registers connectors for an already-trusted Project and ensures `<anchor>/context/` exists.
    pub async fn register_trusted_project(
        &self,
        project_id: ProjectId,
        project_anchor_dir: PathBuf,
        connectors: Vec<Arc<dyn ContextConnector>>,
    ) -> Result<(), ContextError> {
        let notes_dir = project_anchor_dir.join("context");
        tokio::fs::create_dir_all(&notes_dir).await?;
        let notes_connector = Arc::new(LocalDirConnector::new(
            "project_context",
            notes_dir,
            Some("Shared Project Context".to_owned()),
            true,
        )?);

        let mut guard = self
            .projects
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(
            project_id,
            ManagedProjectContext {
                notes_connector,
                connectors,
            },
        );
        Ok(())
    }

    /// Removes every mount of `project_id` (for example when its `project.toml` is no longer
    /// trusted). Returns `true` when the project was registered.
    pub fn unregister_project(&self, project_id: &ProjectId) -> bool {
        let mut guard = self
            .projects
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(project_id).is_some()
    }

    /// Whether `project_id` has registered mounts.
    pub fn is_registered(&self, project_id: &ProjectId) -> bool {
        let guard = self
            .projects
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains_key(project_id)
    }

    /// Lists configured mount summaries for `project_id`.
    pub fn list_mounts(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
    ) -> Result<Vec<ContextMountSummary>, ContextError> {
        self.enforce(ctx, "project", false, "list_mounts")?;
        let connectors = self.project_connectors(project_id)?;
        Ok(connectors
            .into_iter()
            .map(|c| c.describe_for_preamble())
            .collect())
    }

    /// Lists items within a specific `mount_id` after verifying `PolicyGate`.
    pub async fn list_items(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        mount_id: &str,
        subpath: Option<&str>,
    ) -> Result<Vec<ContextItemMeta>, ContextError> {
        let conn = self.find_connector(project_id, mount_id)?;
        self.enforce(ctx, conn.kind(), false, subpath.unwrap_or("/"))?;
        conn.list_items(subpath).await
    }

    /// Searches across all mounts registered for `project_id`.
    pub async fn search(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ContextSearchHit>, ContextError> {
        let connectors = self.project_connectors(project_id)?;
        let mut all_hits = Vec::new();
        for conn in connectors {
            self.enforce(ctx, conn.kind(), false, query)?;
            let mut hits = conn.search(query, limit).await?;
            all_hits.append(&mut hits);
        }
        all_hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.uri.cmp(&b.uri)));
        all_hits.truncate(limit);
        Ok(all_hits)
    }

    /// Searches one mount of `project_id` after verifying `PolicyGate`.
    pub async fn search_mount(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        mount_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ContextSearchHit>, ContextError> {
        let conn = self.find_connector(project_id, mount_id)?;
        self.enforce(ctx, conn.kind(), false, query)?;
        conn.search(query, limit).await
    }

    /// Reads an item from `mount_id` after verifying `PolicyGate`.
    pub async fn read_item(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        mount_id: &str,
        item_uri: &str,
    ) -> Result<ContextItemContent, ContextError> {
        let conn = self.find_connector(project_id, mount_id)?;
        self.enforce(ctx, conn.kind(), false, item_uri)?;
        conn.read_item(item_uri).await
    }

    /// Reads bounded raw bytes from `mount_id` (when supported by the connector) after
    /// verifying `PolicyGate`.
    pub async fn read_raw_bytes(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        mount_id: &str,
        item_uri: &str,
        max_bytes: usize,
    ) -> Result<Option<ContextRawBytes>, ContextError> {
        let conn = self.find_connector(project_id, mount_id)?;
        self.enforce(ctx, conn.kind(), false, item_uri)?;
        conn.read_raw_bytes(item_uri, max_bytes).await
    }

    /// Writes a shared project note into `<project_anchor>/context/<rel_path>` (`FR-U5`).
    pub async fn write_project_note(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        rel_path: &str,
        markdown: &str,
    ) -> Result<String, ContextError> {
        let notes_conn = {
            let guard = self
                .projects
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let proj = guard
                .get(project_id)
                .ok_or_else(|| ContextError::MountNotFound(project_id.to_string()))?;
            Arc::clone(&proj.notes_connector)
        };
        self.enforce(ctx, notes_conn.kind(), true, rel_path)?;
        notes_conn.write_note(rel_path, markdown).await
    }

    /// Deletes a shared project note from `<project_anchor>/context/<rel_path>`, with the same
    /// `PolicyGate` write check as [`Self::write_project_note`].
    pub async fn delete_project_note(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        rel_path: &str,
    ) -> Result<String, ContextError> {
        let notes_conn = {
            let guard = self
                .projects
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let proj = guard
                .get(project_id)
                .ok_or_else(|| ContextError::MountNotFound(project_id.to_string()))?;
            Arc::clone(&proj.notes_connector)
        };
        self.enforce(ctx, notes_conn.kind(), true, rel_path)?;
        notes_conn.delete_note(rel_path).await
    }

    /// Runs `sync_cache_mirror` across all mounts in `project_id` into `<project_anchor>/context-cache`.
    pub async fn sync_all_caches(
        &self,
        ctx: &PolicyCheckContext,
        project_id: &ProjectId,
        cache_dir: &Path,
    ) -> Result<SyncStats, ContextError> {
        let connectors = self.project_connectors(project_id)?;
        let mut total = SyncStats::default();
        for conn in connectors {
            self.enforce(ctx, conn.kind(), true, "sync_cache_mirror")?;
            let stats = conn.sync_cache_mirror(cache_dir).await?;
            total.synced_files += stats.synced_files;
            total.skipped_files += stats.skipped_files;
            total.deleted_files += stats.deleted_files;
        }
        Ok(total)
    }

    fn enforce(
        &self,
        ctx: &PolicyCheckContext,
        mount_kind: &str,
        write: bool,
        target: &str,
    ) -> Result<(), ContextError> {
        let action = PolicyAction::ContextAccess {
            mount_kind: mount_kind.to_owned(),
            write,
            target: target.to_owned(),
        };
        match self.policy_gate.check(ctx, &action) {
            PolicyDecision::Allow => Ok(()),
            PolicyDecision::Deny { reason } => Err(ContextError::PolicyDenied { reason }),
            PolicyDecision::RequireUserApproval { prompt } => {
                Err(ContextError::PolicyRequiresApproval { prompt })
            }
        }
    }

    fn project_connectors(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<Arc<dyn ContextConnector>>, ContextError> {
        let guard = self
            .projects
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let proj = guard
            .get(project_id)
            .ok_or_else(|| ContextError::MountNotFound(project_id.to_string()))?;
        let mut list = vec![Arc::clone(&proj.notes_connector) as Arc<dyn ContextConnector>];
        list.extend(proj.connectors.iter().cloned());
        Ok(list)
    }

    fn find_connector(
        &self,
        project_id: &ProjectId,
        mount_id: &str,
    ) -> Result<Arc<dyn ContextConnector>, ContextError> {
        let list = self.project_connectors(project_id)?;
        list.into_iter()
            .find(|c| c.mount_id() == mount_id)
            .ok_or_else(|| ContextError::MountNotFound(mount_id.to_owned()))
    }
}

/// Sanitizes an arbitrary remote title/ID into a safe cache filename stem.
pub(crate) fn sanitize_cache_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "item".to_owned()
    } else {
        trimmed
    }
}

/// Extracts a concise matching snippet around the first case-insensitive hit of `query`.
pub(crate) fn extract_search_snippet(content: &str, query: &str) -> String {
    let lower_query = query.trim().to_ascii_lowercase();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if lower_query.is_empty() || trimmed.to_ascii_lowercase().contains(&lower_query) {
            return truncate_chars(trimmed, 200);
        }
    }
    truncate_chars(content.trim(), 200)
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::{AllowAllV1PolicyGate, RuleMockPolicyGate};
    use anyhow::Result;
    use bs_proto::{BotId, NodeId, PolicyDecision, SessionKind, TriggerProvenance};
    use tempfile::TempDir;

    fn sample_policy_ctx(project_id: &ProjectId) -> PolicyCheckContext {
        PolicyCheckContext {
            node_id: NodeId::new("node_local"),
            project_id: Some(project_id.clone()),
            bot_id: Some(BotId::new("bot_main")),
            session_id: None,
            session_kind: Some(SessionKind::Chat),
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
        }
    }

    #[tokio::test]
    async fn project_context_manager_enforces_config_trust_and_policy_gate() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let anchor = dir.path().join("project_anchor");
        tokio::fs::create_dir_all(&anchor).await?;
        let project_toml = anchor.join("project.toml");
        tokio::fs::write(
            &project_toml,
            "project_id = \"proj_demo\"\nname = \"Demo\"\n",
        )
        .await?;

        let proj_id = ProjectId::new("proj_demo");
        let allow_gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let mgr = ProjectContextManager::new(db.clone(), allow_gate);

        // 1. Untrusted project.toml must be rejected (SEC-S2).
        let err = mgr
            .register_project_from_disk(proj_id.clone(), &project_toml, anchor.clone(), Vec::new())
            .await
            .expect_err("untrusted project.toml must fail");
        assert!(matches!(err, ContextError::UntrustedConfig { .. }));

        // 2. Trust project.toml -> succeeds and allows writing shared project notes.
        ConfigTrustVerifier::trust_file(&db, &project_toml, "user").await?;
        mgr.register_project_from_disk(proj_id.clone(), &project_toml, anchor.clone(), Vec::new())
            .await?;

        let ctx = sample_policy_ctx(&proj_id);
        let note_uri = mgr
            .write_project_note(
                &ctx,
                &proj_id,
                "decisions/adr-01.md",
                "# ADR 01\nUse SQLite WAL.\n",
            )
            .await?;
        assert_eq!(note_uri, "local://project_context/decisions/adr-01.md");
        assert!(anchor.join("context/decisions/adr-01.md").exists());

        // 3. Policy denial blocks read/write cleanly.
        let deny_gate = Arc::new(RuleMockPolicyGate::new(db.clone()).with_rule(|_, action| {
            if matches!(action, PolicyAction::ContextAccess { write: true, .. }) {
                Some(PolicyDecision::Deny {
                    reason: "read-only policy".to_owned(),
                })
            } else {
                None
            }
        }));
        let denied_mgr = ProjectContextManager::new(db, deny_gate);
        denied_mgr
            .register_trusted_project(proj_id.clone(), anchor, Vec::new())
            .await?;
        let denied = denied_mgr
            .write_project_note(&ctx, &proj_id, "blocked.md", "nope")
            .await
            .expect_err("write must be denied by policy");
        assert!(matches!(denied, ContextError::PolicyDenied { .. }));
        Ok(())
    }
}
