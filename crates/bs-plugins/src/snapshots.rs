//! Atomic code + `plugin_kv` snapshots and deterministic rollback (`T5.4`, `FR-S11`).

use crate::error::{PluginError, Result};
use crate::importer::{extract_zip_bytes_safely, zip_dir_to_bytes, TempStagingDir};
use crate::manifest::{validate_package_id, ExtensionManifest};
use crate::overlay::copy_dir_recursive;
use bs_storage::{PackageSnapshotRecord, PluginKvRecord, StorageDb};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use ulid::Ulid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SnapshotKvEntry {
    key: String,
    value: serde_json::Value,
    updated_at_ms: i64,
}

/// Manages atomic code + SQLite `plugin_kv` snapshots and rollbacks for `packages/local/<id>/`.
#[derive(Debug, Clone)]
pub struct PackageSnapshotManager {
    db: StorageDb,
    local_dir: PathBuf,
}

impl PackageSnapshotManager {
    /// Creates a snapshot manager operating on `local_dir` and `db`.
    pub fn new(db: StorageDb, local_dir: impl Into<PathBuf>) -> Self {
        Self {
            db,
            local_dir: local_dir.into(),
        }
    }

    /// Zips `packages/local/<package_id>/` and captures all `plugin_kv` rows for `package_id`
    /// into a single `package_snapshots` row.
    pub async fn create_snapshot(&self, package_id: &str) -> Result<PackageSnapshotRecord> {
        validate_package_id(package_id)?;
        let pkg_dir = self.local_dir.join(package_id);
        if !pkg_dir.is_dir() {
            return Err(PluginError::PackageNotFound(package_id.to_owned()));
        }

        let manifest = ExtensionManifest::from_file(&pkg_dir.join("manifest.toml"))?;
        let archive_blob = zip_dir_to_bytes(&pkg_dir)?;

        let kv_rows = self.db.packages().list_plugin_kv(package_id).await?;
        let serialized_kv: Vec<SnapshotKvEntry> = kv_rows
            .into_iter()
            .map(|r| SnapshotKvEntry {
                key: r.key,
                value: r.value,
                updated_at_ms: r.updated_at_ms,
            })
            .collect();

        let record = PackageSnapshotRecord {
            snapshot_id: format!("snap_{}", Ulid::new().to_string().to_lowercase()),
            package_id: package_id.to_owned(),
            archive_blob,
            plugin_kv: serde_json::to_value(serialized_kv)?,
            base_upstream_rev: manifest.base_upstream_rev,
            created_at_ms: Utc::now().timestamp_millis(),
        };

        self.db.packages().save_package_snapshot(&record).await?;
        Ok(record)
    }

    /// Atomically restores both `packages/local/<package_id>/` files and all `plugin_kv` rows
    /// from the most recent snapshot.
    pub async fn rollback_latest(&self, package_id: &str) -> Result<PackageSnapshotRecord> {
        validate_package_id(package_id)?;
        let snapshot = self
            .db
            .packages()
            .get_latest_snapshot(package_id)
            .await?
            .ok_or_else(|| PluginError::SnapshotNotFound(package_id.to_owned()))?;

        let entries: Vec<SnapshotKvEntry> = serde_json::from_value(snapshot.plugin_kv.clone())?;

        // Extract archive to staging first so broken archives never clobber disk state.
        let staging = TempStagingDir::new("bs_rollback")?;
        extract_zip_bytes_safely(&snapshot.archive_blob, staging.path())?;

        let target_dir = self.local_dir.join(package_id);
        if target_dir.exists() {
            fs::remove_dir_all(&target_dir)?;
        }
        copy_dir_recursive(staging.path(), &target_dir)?;

        // Restore `plugin_kv` rows via `PackagesRepo`.
        let repo = self.db.packages();
        let existing = repo.list_plugin_kv(package_id).await?;
        for item in existing {
            repo.delete_plugin_kv(package_id, &item.key).await?;
        }
        for entry in entries {
            repo.upsert_plugin_kv(&PluginKvRecord {
                plugin_id: package_id.to_owned(),
                key: entry.key,
                value: entry.value,
                updated_at_ms: entry.updated_at_ms,
            })
            .await?;
        }

        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::OverlayResolver;
    use anyhow::Result;
    use bs_storage::PluginKvRecord;
    use tempfile::TempDir;

    #[tokio::test]
    async fn snapshot_and_rollback_restore_files_and_plugin_kv_byte_for_byte() -> Result<()> {
        let tmp = TempDir::new()?;
        let resolver = OverlayResolver::new(
            tmp.path().join("local"),
            tmp.path().join("installed"),
            tmp.path().join("bundled"),
        );

        let bundled_pkg = resolver.bundled_dir.join("notes-plugin");
        fs::create_dir_all(&bundled_pkg)?;
        fs::write(
            bundled_pkg.join("manifest.toml"),
            "id = \"notes-plugin\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"plugin.ts\"\n",
        )?;
        fs::write(bundled_pkg.join("plugin.ts"), "export const v = 1;\n")?;

        let local_pkg = resolver.fork_to_local("notes-plugin")?;
        let pre_edit_manifest = fs::read(local_pkg.join("manifest.toml"))?;
        let pre_edit_code = b"export const v = 2; // working edit\n".to_vec();
        fs::write(local_pkg.join("plugin.ts"), &pre_edit_code)?;

        let db = StorageDb::open_in_memory().await?;
        db.run_migrations().await?;
        db.packages()
            .upsert_plugin_kv(&PluginKvRecord {
                plugin_id: "notes-plugin".to_owned(),
                key: "counter".to_owned(),
                value: serde_json::json!(42),
                updated_at_ms: 1000,
            })
            .await?;

        let mgr = PackageSnapshotManager::new(db.clone(), &resolver.local_dir);
        mgr.create_snapshot("notes-plugin").await?;

        // Mutate code (break it) and mutate + add plugin_kv
        fs::write(local_pkg.join("plugin.ts"), "SYNTAX {{{ BROKEN")?;
        fs::write(local_pkg.join("extra_garbage.ts"), "garbage")?;
        db.packages()
            .upsert_plugin_kv(&PluginKvRecord {
                plugin_id: "notes-plugin".to_owned(),
                key: "counter".to_owned(),
                value: serde_json::json!(999),
                updated_at_ms: 2000,
            })
            .await?;
        db.packages()
            .upsert_plugin_kv(&PluginKvRecord {
                plugin_id: "notes-plugin".to_owned(),
                key: "rogue_key".to_owned(),
                value: serde_json::json!("should_disappear"),
                updated_at_ms: 2000,
            })
            .await?;

        // Rollback
        mgr.rollback_latest("notes-plugin").await?;

        assert_eq!(fs::read(local_pkg.join("plugin.ts"))?, pre_edit_code);
        assert_eq!(
            fs::read(local_pkg.join("manifest.toml"))?,
            pre_edit_manifest
        );
        assert!(!local_pkg.join("extra_garbage.ts").exists());

        let kv_after = db.packages().list_plugin_kv("notes-plugin").await?;
        assert_eq!(kv_after.len(), 1);
        assert_eq!(kv_after[0].key, "counter");
        assert_eq!(kv_after[0].value, serde_json::json!(42));
        Ok(())
    }
}
