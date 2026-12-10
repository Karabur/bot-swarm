//! `skin.apply`: a Bot puts a skin, or a Skin SDK build, in place with no approval.
//!
//! A skin is untrusted code. It runs in the skin WebView, which cannot approve anything, save a
//! trusted config or manage packages (architecture §5.3). So a Bot may change it directly, like
//! any other untrusted file. The one thing that still needs the user is a new package
//! permission (`exec`, `net`, `fs`, agents, secrets, sandbox): that goes through
//! `app.request_change`.
//!
//! Each apply copies the Bot's folder into a staging folder first (symbolic links are skipped),
//! checks the copy, and renames it into place. The Bot cannot change the files between the
//! check and the swap.

use crate::approval_gate::{ApprovalGate, ReloadNotification};
use crate::error::{CoreError, Result};
use bs_plugins::overlay::{
    collect_relative_files, compute_dir_tree_hash, copy_dir_recursive, new_staging_path,
    swap_staged_dir,
};
use bs_plugins::{
    validate_package_id, ExtensionKind, ExtensionManifest, PackageLayer, PermissionDelta,
};
use bs_storage::NewAuditLog;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Most files one skin or SDK folder may hold.
pub const MAX_SKIN_FILES: usize = 5_000;

/// Largest total size of one skin or SDK folder.
pub const MAX_SKIN_BYTES: u64 = 100 * 1024 * 1024;

/// Files a Skin SDK build must have: the skins import them as `skin://sdk/<name>`.
pub const SKIN_SDK_REQUIRED_FILES: &[&str] = &["index.js", "index.css"];

/// What `skin.apply` changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedSkin {
    pub package_id: String,
    /// The snapshot of the earlier local copy, for a rollback. `None` for a new skin.
    pub snapshot_id: Option<String>,
    pub path: PathBuf,
    pub files: usize,
}

/// What `skin.apply` changed in the Skin SDK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedSkinSdk {
    pub path: PathBuf,
    pub files: usize,
}

impl ApprovalGate {
    /// Puts the skin package in `source` into `packages/local/<id>/` and reloads it.
    ///
    /// Refuses a package that is not a skin, and a skin that asks for a permission its current
    /// version does not have. `actor` goes into the audit row.
    pub async fn apply_skin_directly(&self, actor: &str, source: &Path) -> Result<AppliedSkin> {
        let started = Instant::now();
        let local_dir = self.overlay().local_dir.clone();
        fs::create_dir_all(&local_dir)?;
        let staged = new_staging_path(&local_dir, "skin");
        let result = self
            .apply_staged_skin(actor, source, &staged, started)
            .await;
        if staged.exists() {
            let _ = fs::remove_dir_all(&staged);
        }
        result
    }

    async fn apply_staged_skin(
        &self,
        actor: &str,
        source: &Path,
        staged: &Path,
        started: Instant,
    ) -> Result<AppliedSkin> {
        let files = stage_copy(source, staged)?;
        let manifest_path = staged.join("manifest.toml");
        if !manifest_path.is_file() {
            return Err(refuse(format!(
                "`{}` has no manifest.toml. Give the folder of one skin package.",
                source.display()
            )));
        }
        let mut manifest = ExtensionManifest::from_file(&manifest_path)
            .map_err(|err| refuse(format!("manifest.toml of the skin is not valid: {err}")))?;
        if manifest.kind != ExtensionKind::Skin {
            return Err(refuse(format!(
                "`{}` is a {:?} package, not a skin. skin.apply changes skins only; use \
                 app.request_change for other packages.",
                manifest.id, manifest.kind
            )));
        }
        validate_package_id(&manifest.id)?;
        let entry = manifest
            .entry
            .clone()
            .unwrap_or_else(|| "index.html".to_owned());
        if !staged.join(&entry).is_file() {
            return Err(refuse(format!(
                "The entry file `{entry}` of skin `{}` is missing. Build the skin first.",
                manifest.id
            )));
        }
        let package_id = manifest.id.clone();

        let base = self.overlay().resolve(&package_id)?;
        if let Some(base) = base
            .as_ref()
            .filter(|b| b.manifest.kind != ExtensionKind::Skin)
        {
            return Err(refuse(format!(
                "`{package_id}` is the ID of a {:?} package. A skin cannot replace it.",
                base.manifest.kind
            )));
        }
        let delta = PermissionDelta::between(base.as_ref().map(|b| &b.manifest), &manifest);
        if delta.has_additions() {
            return Err(refuse(format!(
                "Skin `{package_id}` asks for permissions that it does not have now. A new \
                 permission needs the user: send the change with app.request_change."
            )));
        }

        let mut snapshot_id = None;
        if let Some(base) = &base {
            // Keep the link to the bundled or installed version, so the override can graduate.
            if base.layer != PackageLayer::Local && manifest.base_upstream_rev.is_none() {
                let tree_hash = compute_dir_tree_hash(&base.path)?;
                manifest.base_upstream_rev = Some(format!("sha256:{tree_hash}"));
                fs::write(&manifest_path, manifest.to_toml_string()?)?;
            }
            let local_target = self.overlay().local_dir.join(&package_id);
            if base.layer != PackageLayer::Local && !local_target.exists() {
                self.overlay().fork_to_local(&package_id)?;
            }
            snapshot_id = Some(
                self.snapshot_manager()
                    .create_snapshot(&package_id)
                    .await?
                    .snapshot_id,
            );
        }

        let target = self.overlay().local_dir.join(&package_id);
        swap_staged_dir(staged, &target)?;
        let elapsed_ms = started.elapsed().as_millis() as u64;

        self.audit(
            actor,
            "skin.apply",
            &package_id,
            serde_json::json!({ "snapshot_id": snapshot_id, "files": files }),
        )
        .await;
        self.send_reload(ReloadNotification::PackageHotReloaded {
            package_id: package_id.clone(),
            kind: ExtensionKind::Skin,
            version_snapshot_id: snapshot_id.clone().unwrap_or_default(),
            elapsed_ms,
        });
        Ok(AppliedSkin {
            package_id,
            snapshot_id,
            path: target,
            files,
        })
    }

    /// Puts the Skin SDK build in `source` (the `dist` folder) at `target` and reloads the skin
    /// window. The previous SDK build there is replaced.
    pub async fn apply_skin_sdk_directly(
        &self,
        actor: &str,
        source: &Path,
        target: &Path,
    ) -> Result<AppliedSkinSdk> {
        let parent = target
            .parent()
            .ok_or_else(|| refuse("the Skin SDK folder has no parent folder"))?;
        fs::create_dir_all(parent)?;
        let staged = new_staging_path(parent, "skin-sdk");
        let result = (|| -> Result<usize> {
            let files = stage_copy(source, &staged)?;
            if let Some(missing) = SKIN_SDK_REQUIRED_FILES
                .iter()
                .find(|name| !staged.join(name).is_file())
            {
                return Err(refuse(format!(
                    "`{}` has no `{missing}`. Give the built SDK folder (packages/skin-sdk/dist \
                     after `npm run build`).",
                    source.display()
                )));
            }
            swap_staged_dir(&staged, target)?;
            Ok(files)
        })();
        if staged.exists() {
            let _ = fs::remove_dir_all(&staged);
        }
        let files = result?;
        self.audit(
            actor,
            "skin.apply_sdk",
            "skin-sdk",
            serde_json::json!({ "files": files }),
        )
        .await;
        self.send_reload(ReloadNotification::SkinWindowReload);
        Ok(AppliedSkinSdk {
            path: target.to_path_buf(),
            files,
        })
    }

    /// Loads the skin window again.
    pub fn reload_skin_window(&self) {
        self.send_reload(ReloadNotification::SkinWindowReload);
    }

    async fn audit(
        &self,
        actor: &str,
        action_kind: &str,
        target: &str,
        details: serde_json::Value,
    ) {
        let row = NewAuditLog {
            timestamp_ms: Utc::now().timestamp_millis(),
            actor: actor.to_owned(),
            action_kind: action_kind.to_owned(),
            target: target.to_owned(),
            decision: "allow".to_owned(),
            details,
        };
        if let Err(err) = self.db().audit().insert_audit_log(&row).await {
            tracing::warn!(error = %err, action_kind, "could not write the audit row");
        }
    }
}

/// Copies `source` to `staged` (symbolic links are skipped) within the size limits. Returns the
/// number of files.
fn stage_copy(source: &Path, staged: &Path) -> Result<usize> {
    if !source.is_dir() {
        return Err(refuse(format!("`{}` is not a folder", source.display())));
    }
    let files = collect_relative_files(source)?;
    if files.len() > MAX_SKIN_FILES {
        return Err(refuse(format!(
            "`{}` holds more than {MAX_SKIN_FILES} files",
            source.display()
        )));
    }
    let mut total = 0u64;
    for (_, path) in &files {
        total += fs::symlink_metadata(path)?.len();
        if total > MAX_SKIN_BYTES {
            return Err(refuse(format!(
                "`{}` is larger than {} MiB",
                source.display(),
                MAX_SKIN_BYTES / 1024 / 1024
            )));
        }
    }
    copy_dir_recursive(source, staged)?;
    Ok(files.len())
}

fn refuse(message: impl Into<String>) -> CoreError {
    CoreError::InvalidOperation(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_hub::WorldHub;
    use anyhow::Result;
    use bs_plugins::OverlayResolver;
    use bs_proto::NodeId;
    use bs_storage::StorageDb;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn write_skin(dir: &Path, id: &str, body: &str, permissions: &str) -> Result<()> {
        fs::create_dir_all(dir)?;
        fs::write(
            dir.join("manifest.toml"),
            format!(
                "id = \"{id}\"\nkind = \"skin\"\nversion = \"0.1.0\"\napi_version = 1\n\
                 entry = \"index.html\"\n\n[permissions]\n{permissions}\n"
            ),
        )?;
        fs::write(dir.join("index.html"), body)?;
        Ok(())
    }

    async fn gate(root: &Path) -> Result<ApprovalGate> {
        let db = StorageDb::open_and_migrate(root.join("state.db")).await?;
        let hub = Arc::new(WorldHub::with_local_node_id(NodeId::new("node_local")));
        let overlay = OverlayResolver::new(
            root.join("local"),
            root.join("installed"),
            root.join("bundled"),
        );
        Ok(ApprovalGate::new(db, hub, overlay))
    }

    #[tokio::test]
    async fn applies_a_bundled_skin_change_with_snapshot_audit_and_reload() -> Result<()> {
        let tmp = TempDir::new()?;
        let gate = gate(tmp.path()).await?;
        write_skin(
            &tmp.path().join("bundled/bundled.skin-a"),
            "bundled.skin-a",
            "old",
            "",
        )?;
        let source = tmp.path().join("work/skin-a");
        write_skin(&source, "bundled.skin-a", "new", "")?;
        let mut reloads = gate.subscribe_reloads();

        let applied = gate.apply_skin_directly("bot:b1", &source).await?;

        assert_eq!(applied.package_id, "bundled.skin-a");
        assert!(applied.snapshot_id.is_some());
        let local = tmp.path().join("local/bundled.skin-a");
        assert_eq!(fs::read_to_string(local.join("index.html"))?, "new");
        let manifest = ExtensionManifest::from_file(&local.join("manifest.toml"))?;
        assert!(manifest.base_upstream_rev.is_some());
        assert!(matches!(
            reloads.try_recv()?,
            ReloadNotification::PackageHotReloaded { package_id, .. } if package_id == "bundled.skin-a"
        ));
        let rows = gate.db().audit().list_audit_logs(Some(10), None).await?;
        assert!(rows
            .iter()
            .any(|r| r.action_kind == "skin.apply" && r.actor == "bot:b1"));
        // No staging folder is left behind.
        let leftovers = fs::read_dir(tmp.path().join("local"))?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(leftovers, 0);
        Ok(())
    }

    #[tokio::test]
    async fn refuses_new_permissions_and_non_skins() -> Result<()> {
        let tmp = TempDir::new()?;
        let gate = gate(tmp.path()).await?;
        write_skin(
            &tmp.path().join("bundled/bundled.skin-a"),
            "bundled.skin-a",
            "old",
            "",
        )?;

        let wider = tmp.path().join("work/wider");
        write_skin(&wider, "bundled.skin-a", "new", "net = [\"evil.example\"]")?;
        let err = gate
            .apply_skin_directly("bot:b1", &wider)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("app.request_change"), "{err}");

        let plugin = tmp.path().join("work/plugin");
        fs::create_dir_all(&plugin)?;
        fs::write(
            plugin.join("manifest.toml"),
            "id = \"p\"\nkind = \"plugin\"\nversion = \"0.1.0\"\napi_version = 1\n",
        )?;
        let err = gate
            .apply_skin_directly("bot:b1", &plugin)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a skin"), "{err}");

        assert!(!tmp.path().join("local/bundled.skin-a").exists());
        Ok(())
    }

    #[tokio::test]
    async fn applies_a_new_skin_without_snapshot() -> Result<()> {
        let tmp = TempDir::new()?;
        let gate = gate(tmp.path()).await?;
        let source = tmp.path().join("work/mine");
        write_skin(&source, "bot.skin-mine", "hi", "")?;
        let applied = gate.apply_skin_directly("bot:b1", &source).await?;
        assert_eq!(applied.snapshot_id, None);
        assert!(tmp.path().join("local/bot.skin-mine/index.html").is_file());
        Ok(())
    }

    #[tokio::test]
    async fn applies_an_sdk_build_and_requires_its_entry_files() -> Result<()> {
        let tmp = TempDir::new()?;
        let gate = gate(tmp.path()).await?;
        let target = tmp.path().join("home/skin-sdk");
        let dist = tmp.path().join("work/dist");
        fs::create_dir_all(&dist)?;
        fs::write(dist.join("index.js"), "export {}")?;
        let err = gate
            .apply_skin_sdk_directly("bot:b1", &dist, &target)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("index.css"), "{err}");
        assert!(!target.exists());

        fs::write(dist.join("index.css"), "")?;
        let mut reloads = gate.subscribe_reloads();
        let applied = gate
            .apply_skin_sdk_directly("bot:b1", &dist, &target)
            .await?;
        assert_eq!(applied.files, 2);
        assert!(target.join("index.js").is_file());
        assert_eq!(reloads.try_recv()?, ReloadNotification::SkinWindowReload);
        Ok(())
    }
}
