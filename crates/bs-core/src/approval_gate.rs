//! Verification Sandbox, Deterministic Out-of-AI `ApprovalGate`, and `<1s` Hot-Reload (`T5.5`, `FR-U10`, `NFR-S2`, `SEC-U1`, `SEC-S3`).

use crate::error::{CoreError, Result};
use crate::world_hub::WorldHub;
use bs_plugins::overlay::{collect_relative_files, compute_dir_tree_hash, copy_dir_recursive};
use bs_plugins::{
    extract_zip_bytes_safely, run_package_verification, validate_package_id, ExtensionKind,
    OverlayResolver, PackageLayer, PackageSnapshotManager, PermissionDelta,
};
use bs_proto::{BotId, ChangeReqId, SessionId};
use bs_storage::{ChangeRequestRecord, ChangeRequestStatus, NewAuditLog, StorageDb};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use ulid::Ulid;

/// Default QuickJS sandbox verification timeout for staged self-updates (`2,000 ms`).
pub const DEFAULT_VERIFICATION_TIMEOUT_MS: u64 = 2_000;

const RELOAD_CHANNEL_CAPACITY: usize = 256;

/// Package-id namespace reserved for first-party packages shipped in `bundled/`.
///
/// Imported packages may never claim it, so an import cannot shadow (or impersonate) a
/// first-party skin or plugin through the higher-priority `installed/` layer.
pub const RESERVED_BUNDLED_PREFIX: &str = "bundled.";

/// Rationale prefix used for package-import change requests (rendered in `core-approval`).
pub const PACKAGE_IMPORT_RATIONALE_PREFIX: &str = "Install imported package";

/// Single file mutation proposed by an agent via `app.request_change`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedFileChange {
    /// Relative path within the target package directory (e.g. `"plugin.ts"`).
    pub rel_path: String,
    /// `Some(content)` creates/overwrites the file; `None` deletes the file.
    pub new_content: Option<String>,
}

/// Outcome returned immediately to an agent calling [`ApprovalGate::submit_change_request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
// One value exists per submission; boxing the larger variant would only complicate callers.
#[allow(clippy::large_enum_variant)]
pub enum ChangeSubmissionOutcome {
    /// Verification sandbox rejected the change (no files touched, zero user interruption).
    ValidationFailed { errors: Vec<String> },
    /// Verification passed; staged changes are awaiting deterministic user approval.
    QueuedForApproval {
        req_id: ChangeReqId,
        permission_delta: PermissionDelta,
        diff_text: String,
    },
}

/// Deterministic user decision passed to [`ApprovalGate::resolve_change_request`].
///
/// Unreachable from MCP tools or plugin APIs (`SEC-U1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum UserApprovalDecision {
    Approve { note: Option<String> },
    Reject { note: Option<String> },
}

/// Summary returned after [`ApprovalGate::resolve_change_request`] finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResolution {
    pub req_id: ChangeReqId,
    pub target_package_id: String,
    pub approved: bool,
    pub snapshot_id: Option<String>,
    pub applied_path: Option<PathBuf>,
    pub elapsed_ms: u64,
}

/// Live hot-reload notification emitted after an approved package is swapped into `packages/local/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReloadNotification {
    PackageHotReloaded {
        package_id: String,
        kind: ExtensionKind,
        version_snapshot_id: String,
        elapsed_ms: u64,
    },
}

#[derive(Debug)]
struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    fn new(prefix: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}-{}",
            Ulid::new().to_string().to_lowercase()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Where an approved staged package is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedApply {
    /// Agent/self-update edit swapped into `packages/local/<id>/` (with snapshot).
    LocalOverride,
    /// `.zip` import installed into `packages/installed/<id>/`.
    InstallImport,
}

#[derive(Debug)]
struct StagedChangePackage {
    target_package_id: String,
    base_layer: PackageLayer,
    /// Keeps the temp directory alive (deleted on drop) until the request is resolved.
    _staging_dir: StagingDir,
    /// Directory holding the package files to apply (inside `staging_dir`).
    content_dir: PathBuf,
    kind: ExtensionKind,
    apply: StagedApply,
}

/// Core-owned deterministic `SEC-U1` self-update verification sandbox, approval queue,
/// rollback snapshotter, and `<1s` hot-reload broadcaster (`T5.5`).
pub struct ApprovalGate {
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    overlay: OverlayResolver,
    snapshots: PackageSnapshotManager,
    verification_timeout: Duration,
    staged: Mutex<HashMap<ChangeReqId, StagedChangePackage>>,
    reload_tx: broadcast::Sender<ReloadNotification>,
}

impl std::fmt::Debug for ApprovalGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalGate")
            .field("overlay", &self.overlay)
            .field("verification_timeout", &self.verification_timeout)
            .finish_non_exhaustive()
    }
}

impl ApprovalGate {
    /// Creates an [`ApprovalGate`] with the default `2,000 ms` verification sandbox timeout.
    pub fn new(db: StorageDb, world_hub: Arc<WorldHub>, overlay: OverlayResolver) -> Self {
        Self::with_timeout(
            db,
            world_hub,
            overlay,
            Duration::from_millis(DEFAULT_VERIFICATION_TIMEOUT_MS),
        )
    }

    /// Creates an [`ApprovalGate`] with an explicit QuickJS verification timeout.
    pub fn with_timeout(
        db: StorageDb,
        world_hub: Arc<WorldHub>,
        overlay: OverlayResolver,
        verification_timeout: Duration,
    ) -> Self {
        let snapshots = PackageSnapshotManager::new(db.clone(), &overlay.local_dir);
        let (reload_tx, _) = broadcast::channel(RELOAD_CHANNEL_CAPACITY);
        Self {
            db,
            world_hub,
            overlay,
            snapshots,
            verification_timeout,
            staged: Mutex::new(HashMap::new()),
            reload_tx,
        }
    }

    /// Subscribes to [`ReloadNotification`] events emitted when approved edits hot-reload.
    pub fn subscribe_reloads(&self) -> broadcast::Receiver<ReloadNotification> {
        self.reload_tx.subscribe()
    }

    /// The package overlay this gate installs into (bundled, installed and local packages).
    pub fn overlay(&self) -> &OverlayResolver {
        &self.overlay
    }

    /// Returns a reference to the underlying [`PackageSnapshotManager`].
    pub fn snapshot_manager(&self) -> &PackageSnapshotManager {
        &self.snapshots
    }

    /// Stages proposed edits in an isolated temp directory, computes unified diff and
    /// [`PermissionDelta`], runs `run_package_verification`, and either rejects immediately
    /// (`ValidationFailed`) or queues for deterministic Core-only approval (`QueuedForApproval`).
    ///
    /// Never modifies `packages/local/` on submission (`SEC-U1`).
    pub async fn submit_change_request(
        &self,
        session_id: Option<&SessionId>,
        bot_id: Option<&BotId>,
        target_package_id: &str,
        changes: &[ProposedFileChange],
        rationale: &str,
    ) -> Result<ChangeSubmissionOutcome> {
        validate_package_id(target_package_id)?;
        if changes.is_empty() {
            return Err(CoreError::InvalidOperation(
                "change request must include at least one file change".to_owned(),
            ));
        }
        if rationale.trim().is_empty() {
            return Err(CoreError::InvalidOperation(
                "change request rationale cannot be empty".to_owned(),
            ));
        }

        for ch in changes {
            validate_rel_package_path(&ch.rel_path)?;
        }

        let base = self.overlay.resolve(target_package_id)?.ok_or_else(|| {
            bs_plugins::PluginError::PackageNotFound(target_package_id.to_owned())
        })?;

        let staging_dir = StagingDir::new("bs-verify")?;
        copy_dir_recursive(&base.path, staging_dir.path())?;

        for ch in changes {
            let clean_rel = validate_rel_package_path(&ch.rel_path)?;
            let target_file = staging_dir.path().join(&clean_rel);
            match &ch.new_content {
                Some(content) => {
                    if let Some(parent) = target_file.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&target_file, content.as_bytes())?;
                }
                None => {
                    if target_file.exists() {
                        fs::remove_file(&target_file)?;
                    }
                }
            }
        }

        // Run Verification Gate inside isolated staging dir BEFORE queuing approval.
        let verification =
            match run_package_verification(staging_dir.path(), self.verification_timeout).await {
                Ok(res) => res,
                Err(err) => {
                    return Ok(ChangeSubmissionOutcome::ValidationFailed {
                        errors: vec![err.to_string()],
                    });
                }
            };

        if verification.manifest.id != target_package_id {
            return Ok(ChangeSubmissionOutcome::ValidationFailed {
                errors: vec![format!(
                    "manifest id `{}` does not match target package `{target_package_id}`",
                    verification.manifest.id
                )],
            });
        }

        // Preserve `base_upstream_rev` when proposing edits to a bundled/installed package.
        if base.layer != PackageLayer::Local && verification.manifest.base_upstream_rev.is_none() {
            let tree_hash = compute_dir_tree_hash(&base.path)?;
            let mut updated_manifest = verification.manifest.clone();
            updated_manifest.base_upstream_rev = Some(format!("sha256:{tree_hash}"));
            let toml_out = updated_manifest.to_toml_string()?;
            fs::write(staging_dir.path().join("manifest.toml"), toml_out)?;
        }

        let diff_text = compute_unified_dir_diff(&base.path, staging_dir.path())?;
        // Permissions, and for a sandbox extension also its ceiling.
        let permission_delta =
            PermissionDelta::between(Some(&base.manifest), &verification.manifest);

        let req_id = ChangeReqId::new_ulid();
        let record = ChangeRequestRecord {
            req_id: req_id.clone(),
            session_id: session_id.cloned(),
            bot_id: bot_id.cloned(),
            target_package_id: target_package_id.to_owned(),
            rationale: rationale.to_owned(),
            diff_text: diff_text.clone(),
            permission_delta: serde_json::to_value(&permission_delta)?,
            status: ChangeRequestStatus::Pending,
            reviewer_note: None,
            created_at_ms: Utc::now().timestamp_millis(),
            resolved_at_ms: None,
        };

        self.db.packages().insert_change_request(&record).await?;

        {
            let mut guard = self
                .staged
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(
                req_id.clone(),
                StagedChangePackage {
                    target_package_id: target_package_id.to_owned(),
                    base_layer: base.layer,
                    content_dir: staging_dir.path().to_path_buf(),
                    _staging_dir: staging_dir,
                    kind: verification.manifest.kind,
                    apply: StagedApply::LocalOverride,
                },
            );
        }

        self.world_hub.emit_approval_requested(
            req_id.clone(),
            target_package_id.to_owned(),
            rationale.to_owned(),
            bot_id.cloned(),
            session_id.cloned(),
        );

        Ok(ChangeSubmissionOutcome::QueuedForApproval {
            req_id,
            permission_delta,
            diff_text,
        })
    }

    /// Stages a `.zip` package import (`FR-S11`) as a [`ChangeRequestRecord`] instead of installing it.
    ///
    /// The archive is extracted with zip-slip protection into an isolated temp directory, run
    /// through the same verification sandbox as agent edits, and queued for deterministic user
    /// approval in the Core-owned UI (`SEC-U1`). Nothing is written to `packages/` until
    /// [`Self::resolve_change_request`] approves it, which installs into `packages/installed/<id>/`.
    pub async fn submit_package_import(
        &self,
        zip_bytes: &[u8],
        source_label: &str,
        requested_by: &str,
    ) -> Result<ChangeSubmissionOutcome> {
        let staging_dir = StagingDir::new("bs-import")?;
        if let Err(err) = extract_zip_bytes_safely(zip_bytes, staging_dir.path()) {
            return Ok(ChangeSubmissionOutcome::ValidationFailed {
                errors: vec![format!("invalid package archive: {err}")],
            });
        }
        let Some(content_dir) = locate_package_root(staging_dir.path())? else {
            return Ok(ChangeSubmissionOutcome::ValidationFailed {
                errors: vec!["package archive is missing `manifest.toml` at its root".to_owned()],
            });
        };

        let verification =
            match run_package_verification(&content_dir, self.verification_timeout).await {
                Ok(res) => res,
                Err(err) => {
                    return Ok(ChangeSubmissionOutcome::ValidationFailed {
                        errors: vec![err.to_string()],
                    });
                }
            };
        let manifest = verification.manifest;
        if let Err(err) = validate_package_id(&manifest.id) {
            return Ok(ChangeSubmissionOutcome::ValidationFailed {
                errors: vec![err.to_string()],
            });
        }
        if manifest.id.starts_with(RESERVED_BUNDLED_PREFIX) {
            return Ok(ChangeSubmissionOutcome::ValidationFailed {
                errors: vec![format!(
                    "package id `{}` uses the reserved `{RESERVED_BUNDLED_PREFIX}` namespace",
                    manifest.id
                )],
            });
        }

        // Diff and permission delta against the currently installed copy (if any).
        let existing_installed = self
            .overlay
            .resolve_in_layer(PackageLayer::Installed, &manifest.id)?;
        let empty_dir = StagingDir::new("bs-import-base")?;
        let base_path = match &existing_installed {
            Some(pkg) => pkg.path.clone(),
            None => empty_dir.path().to_path_buf(),
        };
        let diff_text = compute_unified_dir_diff(&base_path, &content_dir)?;
        // Permissions, and for a sandbox extension also its ceiling. For a new package the
        // whole ceiling is new.
        let permission_delta = PermissionDelta::between(
            existing_installed.as_ref().map(|pkg| &pkg.manifest),
            &manifest,
        );

        let action = if existing_installed.is_some() {
            "replaces the installed copy"
        } else {
            "new package"
        };
        let rationale = format!(
            "{PACKAGE_IMPORT_RATIONALE_PREFIX} `{}` v{} ({:?}) from `{source_label}` ({action}); requested by {requested_by}",
            manifest.id, manifest.version, manifest.kind
        );

        let req_id = ChangeReqId::new_ulid();
        let record = ChangeRequestRecord {
            req_id: req_id.clone(),
            session_id: None,
            bot_id: None,
            target_package_id: manifest.id.clone(),
            rationale: rationale.clone(),
            diff_text: diff_text.clone(),
            permission_delta: serde_json::to_value(&permission_delta)?,
            status: ChangeRequestStatus::Pending,
            reviewer_note: None,
            created_at_ms: Utc::now().timestamp_millis(),
            resolved_at_ms: None,
        };
        self.db.packages().insert_change_request(&record).await?;

        {
            let mut guard = self
                .staged
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(
                req_id.clone(),
                StagedChangePackage {
                    target_package_id: manifest.id.clone(),
                    base_layer: PackageLayer::Installed,
                    _staging_dir: staging_dir,
                    content_dir,
                    kind: manifest.kind,
                    apply: StagedApply::InstallImport,
                },
            );
        }

        self.world_hub
            .emit_approval_requested(req_id.clone(), manifest.id, rationale, None, None);

        Ok(ChangeSubmissionOutcome::QueuedForApproval {
            req_id,
            permission_delta,
            diff_text,
        })
    }

    /// Deterministic Core-only resolution (`Approve` or `Reject`) invoked exclusively by
    /// trusted Core UI or signed remote approval handlers (`SEC-U1`).
    pub async fn resolve_change_request(
        &self,
        req_id: &ChangeReqId,
        decision: UserApprovalDecision,
        approved_by: &str,
    ) -> Result<ApprovalResolution> {
        let existing = self
            .db
            .packages()
            .get_change_request(req_id)
            .await?
            .ok_or_else(|| {
                CoreError::InvalidOperation(format!("change request `{req_id}` not found"))
            })?;

        if existing.status != ChangeRequestStatus::Pending {
            return Err(CoreError::InvalidOperation(format!(
                "change request `{req_id}` is already `{}`",
                existing.status.as_str()
            )));
        }

        let staged_pkg = {
            let mut guard = self
                .staged
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(req_id)
        };

        let now_ms = Utc::now().timestamp_millis();

        match decision {
            UserApprovalDecision::Reject { note } => {
                drop(staged_pkg);
                self.db
                    .packages()
                    .update_change_request_status(
                        req_id,
                        ChangeRequestStatus::Rejected,
                        note.as_deref(),
                        Some(now_ms),
                    )
                    .await?;

                self.db
                    .audit()
                    .insert_audit_log(&NewAuditLog {
                        timestamp_ms: now_ms,
                        actor: approved_by.to_owned(),
                        action_kind: "approval_gate.reject".to_owned(),
                        target: existing.target_package_id.clone(),
                        decision: "deny".to_owned(),
                        details: serde_json::json!({
                            "req_id": req_id,
                            "note": note,
                        }),
                    })
                    .await?;

                self.world_hub
                    .emit_approval_resolved(req_id.clone(), false, note);

                Ok(ApprovalResolution {
                    req_id: req_id.clone(),
                    target_package_id: existing.target_package_id,
                    approved: false,
                    snapshot_id: None,
                    applied_path: None,
                    elapsed_ms: 0,
                })
            }
            UserApprovalDecision::Approve { note } => {
                let started = Instant::now();
                let staged_pkg = staged_pkg.ok_or_else(|| {
                    CoreError::InvalidOperation(format!(
                        "staged files missing for change request `{req_id}`"
                    ))
                })?;

                let pkg_id = &staged_pkg.target_package_id;
                let (snapshot_id, applied_path) = match staged_pkg.apply {
                    StagedApply::LocalOverride => {
                        let local_target = self.overlay.local_dir.join(pkg_id);

                        // Ensure `packages/local/<id>/` holds the pre-change baseline before snapshotting.
                        if staged_pkg.base_layer != PackageLayer::Local && !local_target.exists() {
                            self.overlay.fork_to_local(pkg_id)?;
                        }
                        let snapshot = self.snapshots.create_snapshot(pkg_id).await?;

                        // Atomically swap staged files into `packages/local/<id>/`.
                        swap_dir_into(&staged_pkg.content_dir, &self.overlay.local_dir, pkg_id)?;
                        (Some(snapshot.snapshot_id), local_target)
                    }
                    StagedApply::InstallImport => {
                        let installed_target = self.overlay.installed_dir.join(pkg_id);
                        swap_dir_into(
                            &staged_pkg.content_dir,
                            &self.overlay.installed_dir,
                            pkg_id,
                        )?;
                        (None, installed_target)
                    }
                };

                self.db
                    .packages()
                    .update_change_request_status(
                        req_id,
                        ChangeRequestStatus::Applied,
                        note.as_deref(),
                        Some(now_ms),
                    )
                    .await?;

                self.db
                    .audit()
                    .insert_audit_log(&NewAuditLog {
                        timestamp_ms: now_ms,
                        actor: approved_by.to_owned(),
                        action_kind: match staged_pkg.apply {
                            StagedApply::LocalOverride => "approval_gate.approve",
                            StagedApply::InstallImport => "approval_gate.approve_import",
                        }
                        .to_owned(),
                        target: pkg_id.clone(),
                        decision: "allow".to_owned(),
                        details: serde_json::json!({
                            "req_id": req_id,
                            "snapshot_id": snapshot_id,
                            "note": note,
                        }),
                    })
                    .await?;

                let elapsed_ms = started.elapsed().as_millis() as u64;

                self.world_hub
                    .emit_approval_resolved(req_id.clone(), true, note);

                let _ = self.reload_tx.send(ReloadNotification::PackageHotReloaded {
                    package_id: pkg_id.clone(),
                    kind: staged_pkg.kind,
                    version_snapshot_id: snapshot_id.clone().unwrap_or_default(),
                    elapsed_ms,
                });

                Ok(ApprovalResolution {
                    req_id: req_id.clone(),
                    target_package_id: pkg_id.clone(),
                    approved: true,
                    snapshot_id,
                    applied_path: Some(applied_path),
                    elapsed_ms,
                })
            }
        }
    }
}

/// Atomically replaces `<parent_dir>/<pkg_id>/` with a copy of `content_dir`.
fn swap_dir_into(content_dir: &Path, parent_dir: &Path, pkg_id: &str) -> Result<()> {
    fs::create_dir_all(parent_dir)?;
    let target = parent_dir.join(pkg_id);
    let swap_tmp = parent_dir.join(format!(
        ".tmp-{pkg_id}-{}",
        Ulid::new().to_string().to_lowercase()
    ));
    if let Err(err) = copy_dir_recursive(content_dir, &swap_tmp) {
        let _ = fs::remove_dir_all(&swap_tmp);
        return Err(err.into());
    }
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    if let Err(err) = fs::rename(&swap_tmp, &target) {
        let _ = fs::remove_dir_all(&swap_tmp);
        return Err(err.into());
    }
    Ok(())
}

/// Finds the directory holding `manifest.toml` in an extracted archive (root or a single top dir).
fn locate_package_root(extracted: &Path) -> Result<Option<PathBuf>> {
    if extracted.join("manifest.toml").is_file() {
        return Ok(Some(extracted.to_path_buf()));
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(extracted)? {
        let path = entry?.path();
        if path.is_dir() {
            subdirs.push(path);
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("manifest.toml").is_file() {
        return Ok(subdirs.pop());
    }
    Ok(None)
}

fn validate_rel_package_path(rel: &str) -> Result<PathBuf> {
    if rel.trim().is_empty() || rel.contains('\0') || rel.contains('\\') {
        return Err(CoreError::InvalidOperation(format!(
            "invalid relative package path `{rel}`"
        )));
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return Err(CoreError::InvalidOperation(format!(
            "absolute package path rejected: `{rel}`"
        )));
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::InvalidOperation(format!(
                    "path traversal rejected in package path: `{rel}`"
                )));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(CoreError::InvalidOperation(format!(
            "empty package path `{rel}`"
        )));
    }
    Ok(clean)
}

fn compute_unified_dir_diff(old_dir: &Path, new_dir: &Path) -> Result<String> {
    let old_files: HashMap<String, PathBuf> =
        collect_relative_files(old_dir)?.into_iter().collect();
    let new_files: HashMap<String, PathBuf> =
        collect_relative_files(new_dir)?.into_iter().collect();

    let mut all_paths = BTreeSet::new();
    all_paths.extend(old_files.keys().cloned());
    all_paths.extend(new_files.keys().cloned());

    let mut out = String::new();
    for rel in all_paths {
        let old_text = match old_files.get(&rel) {
            Some(p) => String::from_utf8_lossy(&fs::read(p)?).into_owned(),
            None => String::new(),
        };
        let new_text = match new_files.get(&rel) {
            Some(p) => String::from_utf8_lossy(&fs::read(p)?).into_owned(),
            None => String::new(),
        };
        if old_text == new_text {
            continue;
        }
        let patch = diffy::create_patch(&old_text, &new_text);
        out.push_str(&format!("--- a/{rel}\n+++ b/{rel}\n{patch}\n"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use bs_proto::{NodeId, WorldDelta};
    use tempfile::TempDir;

    fn setup_bundled_plugin(root: &Path, pkg_id: &str) -> Result<OverlayResolver> {
        let resolver = OverlayResolver::new(
            root.join("local"),
            root.join("installed"),
            root.join("bundled"),
        );
        let bundled_pkg = resolver.bundled_dir.join(pkg_id);
        fs::create_dir_all(&bundled_pkg)?;
        fs::write(
            bundled_pkg.join("manifest.toml"),
            format!(
                r#"id = "{pkg_id}"
kind = "plugin"
version = "1.0.0"
api_version = 1
entry = "plugin.ts"

[permissions]
net = ["api.example.com"]
"#
            ),
        )?;
        fs::write(
            bundled_pkg.join("plugin.ts"),
            "export function greet(name: string): string { return `hi ${name}`; }\n",
        )?;
        fs::write(
            bundled_pkg.join("test.ts"),
            "if (1 + 1 !== 2) { throw new Error('math broke'); }\n",
        )?;
        Ok(resolver)
    }

    #[tokio::test]
    async fn invalid_js_or_failing_test_returns_validation_failed_without_queuing_or_writing_local(
    ) -> Result<()> {
        let tmp = TempDir::new()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let hub = Arc::new(WorldHub::with_local_node_id(NodeId::new("node_local")));
        let overlay = setup_bundled_plugin(tmp.path(), "sample-plugin")?;
        let gate = ApprovalGate::new(db.clone(), Arc::clone(&hub), overlay.clone());

        // 1. Invalid TypeScript/JS syntax -> ValidationFailed immediately.
        let bad_syntax = gate
            .submit_change_request(
                None,
                None,
                "sample-plugin",
                &[ProposedFileChange {
                    rel_path: "plugin.ts".to_owned(),
                    new_content: Some("export function broken( { return ;;;".to_owned()),
                }],
                "Broken syntax test",
            )
            .await?;
        assert!(matches!(
            bad_syntax,
            ChangeSubmissionOutcome::ValidationFailed { .. }
        ));
        assert!(!overlay.local_dir.join("sample-plugin").exists());
        assert!(db.packages().list_change_requests(None).await?.is_empty());

        // 2. Failing test.ts -> ValidationFailed immediately, zero user interruption.
        let failing_test = gate
            .submit_change_request(
                None,
                None,
                "sample-plugin",
                &[ProposedFileChange {
                    rel_path: "test.ts".to_owned(),
                    new_content: Some("throw new Error('unit test failed');\n".to_owned()),
                }],
                "Failing test check",
            )
            .await?;
        assert!(matches!(
            failing_test,
            ChangeSubmissionOutcome::ValidationFailed { .. }
        ));
        assert!(!overlay.local_dir.join("sample-plugin").exists());
        assert!(db.packages().list_change_requests(None).await?.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn valid_change_queues_approval_rejects_cleanly_and_approves_with_snapshot_and_hot_reload(
    ) -> Result<()> {
        let tmp = TempDir::new()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let hub = Arc::new(WorldHub::with_local_node_id(NodeId::new("node_local")));
        let overlay = setup_bundled_plugin(tmp.path(), "sample-plugin")?;
        let gate = ApprovalGate::new(db.clone(), Arc::clone(&hub), overlay.clone());

        let mut world_rx = hub.subscribe();
        let mut reload_rx = gate.subscribe_reloads();
        let session_id = SessionId::new_ulid();
        let bot_id = BotId::new("bot_main");

        // 1. Submit valid edit adding a new network permission -> Rejected cleanly leaves local/ untouched.
        let reject_sub = gate
            .submit_change_request(
                Some(&session_id),
                Some(&bot_id),
                "sample-plugin",
                &[ProposedFileChange {
                    rel_path: "plugin.ts".to_owned(),
                    new_content: Some(
                        "export function greet(name: string): string { return `yo ${name}`; }\n"
                            .to_owned(),
                    ),
                }],
                "Casual greeting",
            )
            .await?;

        let reject_req_id = match reject_sub {
            ChangeSubmissionOutcome::QueuedForApproval { req_id, .. } => req_id,
            other => anyhow::bail!("expected QueuedForApproval, got {other:?}"),
        };
        assert!(!overlay.local_dir.join("sample-plugin").exists());

        let rej_res = gate
            .resolve_change_request(
                &reject_req_id,
                UserApprovalDecision::Reject {
                    note: Some("Prefer formal greeting".to_owned()),
                },
                "user",
            )
            .await?;
        assert!(!rej_res.approved);
        assert!(!overlay.local_dir.join("sample-plugin").exists());
        let rej_rec = db
            .packages()
            .get_change_request(&reject_req_id)
            .await?
            .expect("record exists");
        assert_eq!(rej_rec.status, ChangeRequestStatus::Rejected);

        // 2. Submit valid edit adding `net = ["docs.rs"]` -> QueuedForApproval with PermissionDelta.
        let new_manifest = r#"id = "sample-plugin"
kind = "plugin"
version = "1.0.1"
api_version = 1
entry = "plugin.ts"

[permissions]
net = ["api.example.com", "docs.rs"]
"#;
        let new_code =
            "export function greet(name: string): string { return `hello v2 ${name}`; }\n";

        let approve_sub = gate
            .submit_change_request(
                Some(&session_id),
                Some(&bot_id),
                "sample-plugin",
                &[
                    ProposedFileChange {
                        rel_path: "manifest.toml".to_owned(),
                        new_content: Some(new_manifest.to_owned()),
                    },
                    ProposedFileChange {
                        rel_path: "plugin.ts".to_owned(),
                        new_content: Some(new_code.to_owned()),
                    },
                ],
                "Upgrade greeting and add docs.rs access",
            )
            .await?;

        let (approve_req_id, delta, diff_text) = match approve_sub {
            ChangeSubmissionOutcome::QueuedForApproval {
                req_id,
                permission_delta,
                diff_text,
            } => (req_id, permission_delta, diff_text),
            other => anyhow::bail!("expected QueuedForApproval, got {other:?}"),
        };
        assert_eq!(delta.added_net, vec!["docs.rs"]);
        assert!(delta.added_exec.is_empty());
        assert!(diff_text.contains("+export function greet"));
        assert!(!overlay.local_dir.join("sample-plugin").exists());

        // 3. Deterministic Core-only Approve -> snapshot saved, local/ updated, reload emitted <200ms.
        let res = gate
            .resolve_change_request(
                &approve_req_id,
                UserApprovalDecision::Approve {
                    note: Some("Looks safe".to_owned()),
                },
                "user_mac_ui",
            )
            .await?;
        assert!(res.approved);
        assert!(res.snapshot_id.is_some());
        assert!(res.elapsed_ms < 200, "hot reload took {}ms", res.elapsed_ms);
        assert_eq!(
            fs::read_to_string(overlay.local_dir.join("sample-plugin/plugin.ts"))?,
            new_code
        );

        let reload_evt = reload_rx.try_recv()?;
        assert!(matches!(
            reload_evt,
            ReloadNotification::PackageHotReloaded {
                ref package_id,
                kind: ExtensionKind::Plugin,
                ..
            } if package_id == "sample-plugin"
        ));

        let mut saw_resolved_approved = false;
        while let Ok(delta) = world_rx.try_recv() {
            if matches!(
                delta,
                WorldDelta::ApprovalResolved {
                    change_req_id,
                    approved: true,
                    ..
                } if change_req_id == approve_req_id
            ) {
                saw_resolved_approved = true;
            }
        }
        assert!(saw_resolved_approved);

        // 4. PackageSnapshotManager::rollback_latest restores exact prior bundled state!
        gate.snapshot_manager()
            .rollback_latest("sample-plugin")
            .await?;
        let restored = fs::read_to_string(overlay.local_dir.join("sample-plugin/plugin.ts"))?;
        assert!(restored.contains("return `hi ${name}`"));

        let audit_logs = db.audit().list_audit_logs(None, None).await?;
        assert!(audit_logs
            .iter()
            .any(|a| a.action_kind == "approval_gate.approve"));
        assert!(audit_logs
            .iter()
            .any(|a| a.action_kind == "approval_gate.reject"));
        Ok(())
    }

    fn write_skin_pkg(dir: &Path, id: &str, html: &str) -> Result<()> {
        fs::create_dir_all(dir)?;
        fs::write(
            dir.join("manifest.toml"),
            format!(
                "id = \"{id}\"\nkind = \"skin\"\nversion = \"1.2.0\"\napi_version = 1\nentry = \"index.html\"\n\n[permissions]\nnet = [\"cdn.example.com\"]\n"
            ),
        )?;
        fs::write(dir.join("index.html"), html)?;
        Ok(())
    }

    #[tokio::test]
    async fn package_import_is_queued_and_installs_only_after_approval() -> Result<()> {
        let tmp = TempDir::new()?;
        let db = StorageDb::open_and_migrate(tmp.path().join("state.db")).await?;
        let hub = Arc::new(WorldHub::with_local_node_id(NodeId::new("node_local")));
        let overlay = setup_bundled_plugin(tmp.path(), "sample-plugin")?;
        let gate = ApprovalGate::new(db.clone(), Arc::clone(&hub), overlay.clone());
        let mut world_rx = hub.subscribe();

        // Garbage bytes -> ValidationFailed, nothing queued.
        let garbage = gate
            .submit_package_import(b"not a zip", "garbage.zip", "main-skin")
            .await?;
        assert!(matches!(
            garbage,
            ChangeSubmissionOutcome::ValidationFailed { .. }
        ));

        // Reserved `bundled.` namespace -> ValidationFailed.
        let src = tmp.path().join("src-reserved");
        write_skin_pkg(&src, "bundled.skin-classic-dashboard", "<html>fake</html>")?;
        let reserved = gate
            .submit_package_import(
                &bs_plugins::zip_dir_to_bytes(&src)?,
                "fake.zip",
                "main-skin",
            )
            .await?;
        match reserved {
            ChangeSubmissionOutcome::ValidationFailed { errors } => {
                assert!(errors[0].contains("reserved"), "{errors:?}");
            }
            other => anyhow::bail!("expected ValidationFailed, got {other:?}"),
        }
        assert!(db.packages().list_change_requests(None).await?.is_empty());

        // Valid skin -> queued; installed/ untouched until approval.
        let src = tmp.path().join("src-skin");
        write_skin_pkg(&src, "acme.neon-skin", "<html>neon</html>")?;
        let queued = gate
            .submit_package_import(
                &bs_plugins::zip_dir_to_bytes(&src)?,
                "neon.zip",
                "main-skin",
            )
            .await?;
        let (req_id, delta, diff_text) = match queued {
            ChangeSubmissionOutcome::QueuedForApproval {
                req_id,
                permission_delta,
                diff_text,
            } => (req_id, permission_delta, diff_text),
            other => anyhow::bail!("expected QueuedForApproval, got {other:?}"),
        };
        assert_eq!(delta.added_net, vec!["cdn.example.com"]);
        assert!(diff_text.contains("+<html>neon</html>"));
        assert!(!overlay.installed_dir.join("acme.neon-skin").exists());
        let rec = db
            .packages()
            .get_change_request(&req_id)
            .await?
            .expect("change request persisted");
        assert_eq!(rec.status, ChangeRequestStatus::Pending);
        assert!(rec.rationale.starts_with(PACKAGE_IMPORT_RATIONALE_PREFIX));
        let mut saw_requested = false;
        while let Ok(d) = world_rx.try_recv() {
            if matches!(d, WorldDelta::ApprovalRequested { ref change_req_id, .. } if *change_req_id == req_id)
            {
                saw_requested = true;
            }
        }
        assert!(saw_requested);

        let res = gate
            .resolve_change_request(
                &req_id,
                UserApprovalDecision::Approve { note: None },
                "core-approval",
            )
            .await?;
        assert!(res.approved);
        assert_eq!(res.snapshot_id, None);
        assert_eq!(
            fs::read_to_string(overlay.installed_dir.join("acme.neon-skin/index.html"))?,
            "<html>neon</html>"
        );
        assert!(!overlay.local_dir.join("acme.neon-skin").exists());
        let audit = db
            .audit()
            .list_audit_logs(None, Some("approval_gate.approve_import"))
            .await?;
        assert_eq!(audit.len(), 1);

        // Re-import rejected -> installed copy unchanged.
        write_skin_pkg(&src, "acme.neon-skin", "<html>neon v2</html>")?;
        let again = gate
            .submit_package_import(
                &bs_plugins::zip_dir_to_bytes(&src)?,
                "neon.zip",
                "main-skin",
            )
            .await?;
        let ChangeSubmissionOutcome::QueuedForApproval { req_id: req2, .. } = again else {
            anyhow::bail!("expected QueuedForApproval for re-import");
        };
        gate.resolve_change_request(
            &req2,
            UserApprovalDecision::Reject { note: None },
            "core-approval",
        )
        .await?;
        assert_eq!(
            fs::read_to_string(overlay.installed_dir.join("acme.neon-skin/index.html"))?,
            "<html>neon</html>"
        );
        Ok(())
    }
}
