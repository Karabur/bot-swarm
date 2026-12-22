//! In-app Project file & documentation navigation commands (`project_files_*`).
//!
//! All file operations run through [`bs_runtime::ProjectContext`], which enforces `project.toml`
//! config trust (`SEC-S2`), sandbox deny-list boundaries, canonical path containment, vault
//! credential leases for remote mounts (`ssh_dir`, `google_drive`, `linear`), and secret
//! scrubbing. Only Bot Swarm's own UI (`main-skin` and trusted Core windows) may call these
//! commands.

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{classify_ipc_caller, now_ms_i64};
use crate::state::DesktopHostState;
use base64::Engine as _;
use bs_core::{ContextMountSummary, MAX_CONTEXT_ITEM_BYTES};
use bs_proto::{
    sniff_image_mime, PolicyCheckContext, ProjectId, TriggerProvenance, MAX_CHAT_ATTACHMENT_BYTES,
};
use bs_runtime::NOTES_MOUNT_ID;
use bs_storage::{RecentFileRecord, StoredTrustStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tauri::{State, WebviewWindow};

const DEFAULT_RECENT_LIMIT: usize = 20;
const MAX_RECENT_LIMIT: usize = 100;
const DEFAULT_SEARCH_LIMIT: usize = 30;
const BINARY_SNIFF_BYTES: usize = 8192;

/// One connected resource (context mount) of a Project, ready for the Files UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFileMount {
    pub mount_id: String,
    /// `"local_dir"`, `"ssh_dir"`, `"google_drive"`, `"linear"`, or `"plugin"`.
    pub kind: String,
    /// Human-readable display label (e.g. folder basename, custom label, `"Shared Notes"`).
    pub label: String,
    /// Secondary detail (path, host, folder id, team).
    pub detail: String,
    /// `true` for the Project's writable shared notes mount (`project_context`).
    pub writable: bool,
    /// `true` for mounts that require network access (`ssh_dir`, `google_drive`, `linear`).
    pub remote: bool,
    /// Canonical filesystem root for local folder mounts (absent for `project_context` and remote
    /// mounts, which Bots read via canonical context URIs).
    pub root_path: Option<String>,
}

/// Result of `project_files_mounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFilesMountsView {
    pub project_id: ProjectId,
    pub mounts: Vec<ProjectFileMount>,
    /// Mounts that could not be opened, and why.
    pub notices: Vec<String>,
    /// `true` when `project.toml` waits for user approval so mounts stay off.
    pub pending_config_trust: bool,
}

/// One folder or file inside a Project resource (`project_files_list`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFileEntry {
    pub mount_id: String,
    /// Canonical context URI (`local://...`, `ssh://...`, `gdrive://...`, `linear://...`).
    pub uri: String,
    /// Display name of the file or folder.
    pub name: String,
    /// Relative path inside the mount (or remote folder/item id for flat/ID-addressed mounts).
    pub rel_path: String,
    /// Path or URI to insert into the chat input when the user references this item.
    pub insert_path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    pub modified_ms: Option<i64>,
}

/// Result of `project_files_list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFilesListView {
    pub project_id: ProjectId,
    pub mount_id: String,
    pub subpath: String,
    pub items: Vec<ProjectFileEntry>,
}

/// How the in-app viewer displays a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileContentKind {
    Markdown,
    Text,
    Image,
    Binary,
}

/// Result of `project_files_read` and `project_files_write_note`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFileContentView {
    pub project_id: ProjectId,
    pub mount_id: String,
    pub mount_kind: String,
    pub mount_label: String,
    pub uri: String,
    pub name: String,
    pub display_path: String,
    pub insert_path: String,
    pub writable: bool,
    pub mime_type: String,
    pub content_kind: FileContentKind,
    /// Text or Markdown body (empty for `image` and `binary`).
    pub content: String,
    /// `data:<mime>;base64,…` for `image`.
    pub data_url: Option<String>,
    pub size_bytes: Option<u64>,
    pub total_lines: usize,
    pub truncated: bool,
}

/// One search match returned by `project_files_search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFileSearchHit {
    pub mount_id: String,
    pub mount_kind: String,
    pub mount_label: String,
    pub uri: String,
    pub name: String,
    pub display_path: String,
    pub insert_path: String,
    pub snippet: String,
    pub score: usize,
}

/// Result of `project_files_search`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFilesSearchView {
    pub project_id: ProjectId,
    pub hits: Vec<ProjectFileSearchHit>,
    pub errors: Vec<String>,
    /// `true` when remote mounts were skipped because `include_remote` was false.
    pub skipped_remote: bool,
}

/// One entry of `project_files_recent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFileView {
    pub project_id: ProjectId,
    pub mount_id: String,
    pub mount_kind: String,
    pub uri: String,
    pub name: String,
    pub display_path: String,
    pub insert_path: String,
    pub opened_at_ms: i64,
}

impl From<RecentFileRecord> for RecentFileView {
    fn from(r: RecentFileRecord) -> Self {
        Self {
            project_id: r.project_id,
            mount_id: r.mount_id,
            mount_kind: r.mount_kind,
            uri: r.uri,
            name: r.name,
            display_path: r.display_path,
            insert_path: r.insert_path,
            opened_at_ms: r.opened_at_ms,
        }
    }
}

fn ensure_own_ui_caller(state: &DesktopHostState, window_label: &str) -> Result<()> {
    if classify_ipc_caller(state, window_label).is_own_ui() {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        })
    }
}

fn interactive_policy_ctx(state: &DesktopHostState, project_id: ProjectId) -> PolicyCheckContext {
    PolicyCheckContext {
        node_id: state.world_hub.local_node_id().clone(),
        project_id: Some(project_id),
        bot_id: None,
        session_id: None,
        session_kind: None,
        trigger_provenance: Some(TriggerProvenance::UserInteractive),
    }
}

fn mount_view_from_summary(summary: ContextMountSummary) -> ProjectFileMount {
    if summary.mount_id == NOTES_MOUNT_ID {
        return ProjectFileMount {
            mount_id: summary.mount_id,
            kind: summary.kind,
            label: "Shared Notes".to_owned(),
            detail: "Project context notes".to_owned(),
            writable: summary.writable,
            remote: false,
            root_path: None,
        };
    }

    match summary.kind.as_str() {
        "local_dir" => {
            let root_path = summary.details.strip_prefix("root=").map(str::to_owned);
            let label = if summary.label == summary.mount_id {
                root_path
                    .as_deref()
                    .and_then(|p| Path::new(p).file_name())
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| summary.label.clone())
            } else {
                summary.label.clone()
            };
            let detail = root_path.clone().unwrap_or(summary.details);
            ProjectFileMount {
                mount_id: summary.mount_id,
                kind: summary.kind,
                label,
                detail,
                writable: summary.writable,
                remote: false,
                root_path,
            }
        }
        "google_drive" => {
            let folder_id = summary
                .details
                .split(',')
                .find_map(|part| part.trim().strip_prefix("folder_id="))
                .unwrap_or_default()
                .to_owned();
            ProjectFileMount {
                mount_id: summary.mount_id,
                kind: summary.kind,
                label: "Google Drive".to_owned(),
                detail: if folder_id.is_empty() {
                    summary.label
                } else {
                    folder_id
                },
                writable: false,
                remote: true,
                root_path: None,
            }
        }
        "ssh_dir" => ProjectFileMount {
            mount_id: summary.mount_id,
            kind: summary.kind,
            label: summary.label,
            detail: summary.details,
            writable: false,
            remote: true,
            root_path: None,
        },
        "linear" => ProjectFileMount {
            mount_id: summary.mount_id,
            kind: summary.kind,
            label: summary.label,
            detail: summary.details,
            writable: false,
            remote: true,
            root_path: None,
        },
        _ => ProjectFileMount {
            mount_id: summary.mount_id,
            kind: summary.kind,
            label: summary.label,
            detail: summary.details,
            writable: summary.writable,
            remote: true,
            root_path: None,
        },
    }
}

fn rel_path_from_uri(uri: &str, mount_id: &str) -> String {
    for scheme in ["local://", "ssh://"] {
        if let Some(rest) = uri
            .strip_prefix(scheme)
            .and_then(|r| r.strip_prefix(mount_id))
        {
            return rest.trim_start_matches('/').to_owned();
        }
    }
    if let Some(id) = uri.strip_prefix("gdrive://") {
        return id.to_owned();
    }
    if let Some(id) = uri.strip_prefix("linear://issue/") {
        return id.to_owned();
    }
    uri.to_owned()
}

fn insert_path_for(mount: &ProjectFileMount, uri: &str, rel_path: &str) -> String {
    if let Some(root) = &mount.root_path {
        if !rel_path.is_empty() {
            return PathBuf::from(root)
                .join(rel_path)
                .to_string_lossy()
                .into_owned();
        }
        return root.clone();
    }
    uri.to_owned()
}

fn file_name_from_path(path: &str) -> String {
    path.rsplit('/')
        .find(|seg| !seg.is_empty())
        .unwrap_or(path)
        .to_owned()
}

fn heading_from_markdown(content: &str) -> Option<String> {
    content.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix("# ")
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
    })
}

fn looks_binary(bytes: &[u8], file_size: u64) -> bool {
    let probe = &bytes[..bytes.len().min(BINARY_SNIFF_BYTES)];
    if probe.contains(&0) {
        return true;
    }
    if file_size as usize <= bytes.len() && std::str::from_utf8(bytes).is_err() {
        return true;
    }
    false
}

/// Loads mount metadata for a trusted Project, ordering configured resources first and
/// `Shared Notes` (`project_context`) at the end.
async fn load_mounts_map(
    state: &DesktopHostState,
    pid: &ProjectId,
) -> Result<(Vec<ProjectFileMount>, Vec<String>)> {
    let ctx = interactive_policy_ctx(state, pid.clone());
    let view = state
        .project_context
        .list_mounts(&ctx)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    let mut configured = Vec::new();
    let mut notes = Vec::new();
    for summary in view.mounts {
        let mount = mount_view_from_summary(summary);
        if mount.mount_id == NOTES_MOUNT_ID {
            notes.push(mount);
        } else {
            configured.push(mount);
        }
    }
    configured.extend(notes);
    Ok((configured, view.notices))
}

// ============================================================================
// Pure testable implementation functions (`*_impl`)
// ============================================================================

/// Lists all connected resources (mounts) of `project_id`.
pub async fn project_files_mounts_impl(
    state: &DesktopHostState,
    project_id: String,
) -> Result<ProjectFilesMountsView> {
    let pid = project_id.parse::<ProjectId>()?;
    let Some(record) = state.db.projects().get_project(&pid).await? else {
        return Err(DesktopError::NotFound(format!("project `{pid}`")));
    };
    if record.trust_status != StoredTrustStatus::Trusted {
        return Ok(ProjectFilesMountsView {
            project_id: pid,
            mounts: Vec::new(),
            notices: vec![
                "This Project has configuration changes waiting for your approval. Approve its \
                 project.toml to browse connected resources."
                    .to_owned(),
            ],
            pending_config_trust: true,
        });
    }
    match load_mounts_map(state, &pid).await {
        Ok((mounts, notices)) => Ok(ProjectFilesMountsView {
            project_id: pid,
            mounts,
            notices,
            pending_config_trust: false,
        }),
        Err(DesktopError::InvalidArgument(msg)) if msg.contains("approve") => {
            Ok(ProjectFilesMountsView {
                project_id: pid,
                mounts: Vec::new(),
                notices: vec![msg],
                pending_config_trust: true,
            })
        }
        Err(err) => Err(err),
    }
}

/// Lists folders and files under `subpath` (or root) of `mount_id` in `project_id`.
pub async fn project_files_list_impl(
    state: &DesktopHostState,
    project_id: String,
    mount_id: String,
    subpath: Option<String>,
) -> Result<ProjectFilesListView> {
    let pid = project_id.parse::<ProjectId>()?;
    let (mounts, _) = load_mounts_map(state, &pid).await?;
    let mount = mounts
        .iter()
        .find(|m| m.mount_id == mount_id)
        .ok_or_else(|| DesktopError::NotFound(format!("mount `{mount_id}`")))?;

    let clean_sub = subpath.unwrap_or_default().trim().to_owned();
    let ctx = interactive_policy_ctx(state, pid.clone());
    let listed = state
        .project_context
        .list(
            &ctx,
            (!clean_sub.is_empty()).then_some(clean_sub.as_str()),
            Some(&mount_id),
        )
        .await
        .map_err(DesktopError::InvalidArgument)?;

    let items = listed
        .items
        .into_iter()
        .map(|item| {
            let rel_path = rel_path_from_uri(&item.uri, &mount_id);
            let insert_path = insert_path_for(mount, &item.uri, &rel_path);
            ProjectFileEntry {
                mount_id: mount_id.clone(),
                uri: item.uri,
                name: item.name,
                rel_path,
                insert_path,
                is_dir: item.is_dir,
                size_bytes: item.size_bytes,
                modified_ms: item.modified_ms,
            }
        })
        .collect();

    Ok(ProjectFilesListView {
        project_id: pid,
        mount_id,
        subpath: clean_sub,
        items,
    })
}

/// Reads a file for the in-app viewer and (by default) records it in `recent_files`.
pub async fn project_files_read_impl(
    state: &DesktopHostState,
    project_id: String,
    mount_id: String,
    uri: String,
    display_name: Option<String>,
    record_recent: Option<bool>,
) -> Result<ProjectFileContentView> {
    let pid = project_id.parse::<ProjectId>()?;
    let (mounts, _) = load_mounts_map(state, &pid).await?;
    let mount = mounts
        .into_iter()
        .find(|m| m.mount_id == mount_id)
        .ok_or_else(|| DesktopError::NotFound(format!("mount `{mount_id}`")))?;

    let ctx = interactive_policy_ctx(state, pid.clone());
    let view = if let Some(raw) = state
        .project_context
        .read_raw(&ctx, &uri, &mount_id, MAX_CHAT_ATTACHMENT_BYTES + 1)
        .await
        .map_err(DesktopError::InvalidArgument)?
    {
        let bs_core::ContextRawBytes {
            bytes,
            total_size: file_size,
            mime_type: guessed_mime,
            uri: canonical_uri,
        } = raw;
        let rel_path = rel_path_from_uri(&canonical_uri, &mount_id);
        let name = display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| file_name_from_path(&rel_path));
        let insert_path = insert_path_for(&mount, &canonical_uri, &rel_path);

        if let Some(sniffed) = sniff_image_mime(&bytes) {
            if file_size <= MAX_CHAT_ATTACHMENT_BYTES as u64 {
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                ProjectFileContentView {
                    project_id: pid.clone(),
                    mount_id: mount.mount_id.clone(),
                    mount_kind: mount.kind.clone(),
                    mount_label: mount.label.clone(),
                    uri: canonical_uri,
                    name,
                    display_path: rel_path,
                    insert_path,
                    writable: mount.writable,
                    mime_type: sniffed.to_owned(),
                    content_kind: FileContentKind::Image,
                    content: String::new(),
                    data_url: Some(format!("data:{sniffed};base64,{encoded}")),
                    size_bytes: Some(file_size),
                    total_lines: 0,
                    truncated: false,
                }
            } else {
                ProjectFileContentView {
                    project_id: pid.clone(),
                    mount_id: mount.mount_id.clone(),
                    mount_kind: mount.kind.clone(),
                    mount_label: mount.label.clone(),
                    uri: canonical_uri,
                    name,
                    display_path: rel_path,
                    insert_path,
                    writable: mount.writable,
                    mime_type: sniffed.to_owned(),
                    content_kind: FileContentKind::Binary,
                    content: String::new(),
                    data_url: None,
                    size_bytes: Some(file_size),
                    total_lines: 0,
                    truncated: true,
                }
            }
        } else if looks_binary(&bytes, file_size) {
            ProjectFileContentView {
                project_id: pid.clone(),
                mount_id: mount.mount_id.clone(),
                mount_kind: mount.kind.clone(),
                mount_label: mount.label.clone(),
                uri: canonical_uri,
                name,
                display_path: rel_path,
                insert_path,
                writable: mount.writable,
                mime_type: guessed_mime,
                content_kind: FileContentKind::Binary,
                content: String::new(),
                data_url: None,
                size_bytes: Some(file_size),
                total_lines: 0,
                truncated: false,
            }
        } else {
            let truncated = file_size as usize > MAX_CONTEXT_ITEM_BYTES;
            let slice = &bytes[..bytes.len().min(MAX_CONTEXT_ITEM_BYTES)];
            let raw_text = String::from_utf8_lossy(slice);
            let content = state.scrubber.current().scrub_str(&raw_text);
            let total_lines = content.lines().count();
            let content_kind = if guessed_mime == "text/markdown" {
                FileContentKind::Markdown
            } else {
                FileContentKind::Text
            };
            ProjectFileContentView {
                project_id: pid.clone(),
                mount_id: mount.mount_id.clone(),
                mount_kind: mount.kind.clone(),
                mount_label: mount.label.clone(),
                uri: canonical_uri,
                name,
                display_path: rel_path,
                insert_path,
                writable: mount.writable,
                mime_type: guessed_mime,
                content_kind,
                content,
                data_url: None,
                size_bytes: Some(file_size),
                total_lines,
                truncated,
            }
        }
    } else {
        let item = state
            .project_context
            .read(&ctx, &uri, Some(&mount_id), None, None)
            .await
            .map_err(DesktopError::InvalidArgument)?;
        let rel_path = rel_path_from_uri(&item.uri, &mount_id);
        let fallback_name = if mount.kind == "google_drive" || mount.kind == "linear" {
            heading_from_markdown(&item.content).unwrap_or_else(|| file_name_from_path(&rel_path))
        } else {
            file_name_from_path(&rel_path)
        };
        let name = display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(fallback_name);
        let display_path = if mount.kind == "google_drive" || mount.kind == "linear" {
            name.clone()
        } else {
            rel_path.clone()
        };
        let insert_path = insert_path_for(&mount, &item.uri, &rel_path);
        let content_kind = if item.mime_type == "text/markdown" {
            FileContentKind::Markdown
        } else {
            FileContentKind::Text
        };
        let size_bytes = Some(item.content.len() as u64);
        ProjectFileContentView {
            project_id: pid.clone(),
            mount_id: mount.mount_id.clone(),
            mount_kind: mount.kind.clone(),
            mount_label: mount.label.clone(),
            uri: item.uri,
            name,
            display_path,
            insert_path,
            writable: mount.writable,
            mime_type: item.mime_type,
            content_kind,
            content: item.content,
            data_url: None,
            size_bytes,
            total_lines: item.total_lines,
            truncated: item.truncated,
        }
    };

    if record_recent.unwrap_or(true) {
        let record = RecentFileRecord {
            project_id: view.project_id.clone(),
            mount_id: view.mount_id.clone(),
            uri: view.uri.clone(),
            name: view.name.clone(),
            display_path: view.display_path.clone(),
            insert_path: view.insert_path.clone(),
            mount_kind: view.mount_kind.clone(),
            opened_at_ms: now_ms_i64(),
        };
        if let Err(err) = state.db.recent_files().record(&record).await {
            tracing::warn!(error = %err, "could not record recent file");
        }
    }

    Ok(view)
}

/// Searches across connected resources of `project_id`. When `mount_id` is `None` and
/// `include_remote` is false (default), searches only local mounts so typing stays instant.
pub async fn project_files_search_impl(
    state: &DesktopHostState,
    project_id: String,
    query: String,
    mount_id: Option<String>,
    include_remote: Option<bool>,
    limit: Option<u32>,
) -> Result<ProjectFilesSearchView> {
    let pid = project_id.parse::<ProjectId>()?;
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(ProjectFilesSearchView {
            project_id: pid,
            hits: Vec::new(),
            errors: Vec::new(),
            skipped_remote: false,
        });
    }
    let (mounts, _) = load_mounts_map(state, &pid).await?;
    let mount_by_id: HashMap<&str, &ProjectFileMount> =
        mounts.iter().map(|m| (m.mount_id.as_str(), m)).collect();

    let ctx = interactive_policy_ctx(state, pid.clone());
    let cap = limit
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, 100);
    let (outcome, skipped_remote) = state
        .project_context
        .search_scoped(
            &ctx,
            trimmed,
            mount_id.as_deref().filter(|m| !m.trim().is_empty()),
            include_remote.unwrap_or(false),
            Some(cap),
        )
        .await
        .map_err(DesktopError::InvalidArgument)?;

    let hits = outcome
        .hits
        .into_iter()
        .map(|hit| {
            let mount = mount_by_id.get(hit.mount_id.as_str()).copied();
            let rel_path = rel_path_from_uri(&hit.uri, &hit.mount_id);
            let mount_kind = mount.map(|m| m.kind.clone()).unwrap_or_default();
            let mount_label = mount
                .map(|m| m.label.clone())
                .unwrap_or_else(|| hit.mount_id.clone());
            let name = if mount_kind == "google_drive" || mount_kind == "linear" {
                hit.title.clone()
            } else {
                file_name_from_path(&rel_path)
            };
            let display_path = if mount_kind == "google_drive" || mount_kind == "linear" {
                hit.title.clone()
            } else {
                rel_path.clone()
            };
            let insert_path = mount
                .map(|m| insert_path_for(m, &hit.uri, &rel_path))
                .unwrap_or_else(|| hit.uri.clone());
            ProjectFileSearchHit {
                mount_id: hit.mount_id,
                mount_kind,
                mount_label,
                uri: hit.uri,
                name,
                display_path,
                insert_path,
                snippet: hit.snippet,
                score: hit.score,
            }
        })
        .collect();

    Ok(ProjectFilesSearchView {
        project_id: pid,
        hits,
        errors: outcome.errors,
        skipped_remote,
    })
}

/// Lists recently opened or referenced files (for one Project or globally across all Projects).
pub async fn project_files_recent_impl(
    state: &DesktopHostState,
    project_id: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<RecentFileView>> {
    let pid = project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::parse::<ProjectId>)
        .transpose()?;
    let cap = limit
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_RECENT_LIMIT)
        .clamp(1, MAX_RECENT_LIMIT);
    let rows = state.db.recent_files().list(pid.as_ref(), cap).await?;
    Ok(rows.into_iter().map(RecentFileView::from).collect())
}

/// Records a file in `recent_files` (used when inserting a path from Quick Nav without opening
/// the full viewer).
#[allow(clippy::too_many_arguments)]
pub async fn project_files_record_recent_impl(
    state: &DesktopHostState,
    project_id: String,
    mount_id: String,
    uri: String,
    name: String,
    display_path: String,
    insert_path: String,
    mount_kind: String,
) -> Result<()> {
    let pid = project_id.parse::<ProjectId>()?;
    if state.db.projects().get_project(&pid).await?.is_none() {
        return Err(DesktopError::NotFound(format!("project `{pid}`")));
    }
    if mount_id.trim().is_empty() || uri.trim().is_empty() || name.trim().is_empty() {
        return Err(DesktopError::InvalidArgument(
            "recent file entry requires non-empty mount_id, uri, and name".to_owned(),
        ));
    }
    state
        .db
        .recent_files()
        .record(&RecentFileRecord {
            project_id: pid,
            mount_id,
            uri,
            name,
            display_path,
            insert_path,
            mount_kind,
            opened_at_ms: now_ms_i64(),
        })
        .await?;
    Ok(())
}

/// Creates or updates a Markdown note in the Project's writable Shared Notes (`project_context`),
/// returning the saved file ready for the viewer.
pub async fn project_files_write_note_impl(
    state: &DesktopHostState,
    project_id: String,
    relative_path: String,
    content: String,
) -> Result<ProjectFileContentView> {
    let pid = project_id.parse::<ProjectId>()?;
    let trimmed = relative_path.trim();
    if trimmed.is_empty() {
        return Err(DesktopError::InvalidArgument(
            "note path cannot be empty".to_owned(),
        ));
    }
    let ctx = interactive_policy_ctx(state, pid.clone());
    let uri = state
        .project_context
        .write_project_note(&ctx, trimmed, &content, false)
        .await
        .map_err(DesktopError::InvalidArgument)?;
    project_files_read_impl(
        state,
        pid.as_str().to_owned(),
        NOTES_MOUNT_ID.to_owned(),
        uri,
        None,
        Some(true),
    )
    .await
}

// ============================================================================
// Tauri IPC commands (`#[tauri::command(rename_all = "snake_case")]`)
// ============================================================================

#[tauri::command(rename_all = "snake_case")]
pub async fn project_files_mounts(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
) -> Result<ProjectFilesMountsView> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_mounts_impl(state.inner(), project_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn project_files_list(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    mount_id: String,
    subpath: Option<String>,
) -> Result<ProjectFilesListView> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_list_impl(state.inner(), project_id, mount_id, subpath).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn project_files_read(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    mount_id: String,
    uri: String,
    display_name: Option<String>,
    record_recent: Option<bool>,
) -> Result<ProjectFileContentView> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_read_impl(
        state.inner(),
        project_id,
        mount_id,
        uri,
        display_name,
        record_recent,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn project_files_search(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    query: String,
    mount_id: Option<String>,
    include_remote: Option<bool>,
    limit: Option<u32>,
) -> Result<ProjectFilesSearchView> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_search_impl(
        state.inner(),
        project_id,
        query,
        mount_id,
        include_remote,
        limit,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn project_files_recent(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<RecentFileView>> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_recent_impl(state.inner(), project_id, limit).await
}

#[tauri::command(rename_all = "snake_case")]
#[allow(clippy::too_many_arguments)]
pub async fn project_files_record_recent(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    mount_id: String,
    uri: String,
    name: String,
    display_path: String,
    insert_path: String,
    mount_kind: String,
) -> Result<()> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_record_recent_impl(
        state.inner(),
        project_id,
        mount_id,
        uri,
        name,
        display_path,
        insert_path,
        mount_kind,
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn project_files_write_note(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    project_id: String,
    relative_path: String,
    content: String,
) -> Result<ProjectFileContentView> {
    ensure_own_ui_caller(state.inner(), window.label())?;
    project_files_write_note_impl(state.inner(), project_id, relative_path, content).await
}
