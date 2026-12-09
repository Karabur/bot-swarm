//! Periodic storage maintenance: snapshots of `state.db` (review-3 F3), retention of the
//! append-only tables and space reclamation (review-3 F9).
//!
//! The desktop app and the headless daemon run [`run_maintenance_loop`] while they own
//! the home. Settings come from `<home>/storage.toml`; every key is optional:
//!
//! ```toml
//! [snapshots]
//! interval_hours = 24     # 0 turns periodic snapshots off
//! keep = 7                # newest `auto` snapshots kept
//! pre_migration_keep = 5  # newest `pre-migration` snapshots kept
//! pre_restore_keep = 5    # newest `pre-restore` snapshots kept
//!
//! [retention]             # days; 0 keeps rows forever (rules: crate::retention)
//! session_events_days = 180
//! session_events_keep_tail = 200
//! group_messages_days = 365
//! audit_logs_days = 365
//! token_usage_days = 365
//! consumed_signed_approvals_days = 30
//! workflow_runs_days = 90
//! ```

use crate::attachments::{AttachmentSweepReport, ATTACHMENT_SWEEP_GRACE};
use crate::backup::{backups_dir, list_snapshots, prune_snapshots, SnapshotKind};
use crate::db::StorageDb;
use crate::error::Result;
use crate::retention::{RetentionPolicy, RetentionReport};
use serde::Deserialize;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tracing::{info, warn};

/// File name of the storage settings in the home directory.
pub const STORAGE_POLICY_FILE: &str = "storage.toml";

/// Delay before the first maintenance pass after start-up.
pub const FIRST_PASS_DELAY: Duration = Duration::from_secs(120);

/// How often the maintenance loop wakes up.
pub const MAINTENANCE_TICK: Duration = Duration::from_secs(60 * 60);

/// Storage maintenance settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StoragePolicy {
    /// Snapshot settings.
    pub snapshots: SnapshotPolicy,
    /// Retention limits of the append-only tables.
    pub retention: RetentionPolicy,
}

/// Snapshot settings (`[snapshots]`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SnapshotPolicy {
    /// Hours between periodic snapshots; `0` turns them off.
    pub interval_hours: u64,
    /// Newest periodic snapshots kept.
    pub keep: usize,
    /// Newest pre-migration snapshots kept.
    pub pre_migration_keep: usize,
    /// Newest pre-restore snapshots kept.
    pub pre_restore_keep: usize,
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        Self {
            interval_hours: 24,
            keep: 7,
            pre_migration_keep: 5,
            pre_restore_keep: 5,
        }
    }
}

impl StoragePolicy {
    /// Reads `<home>/storage.toml`; a missing file gives the defaults.
    pub fn load(home_dir: &Path) -> Result<Self> {
        let path = home_dir.join(STORAGE_POLICY_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(toml::from_str(&text)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }

    /// Like [`Self::load`], but logs a bad file and falls back to the defaults, so a
    /// typo in `storage.toml` never stops the app.
    pub fn load_or_default(home_dir: &Path) -> Self {
        Self::load(home_dir).unwrap_or_else(|err| {
            warn!(%err, "ignoring invalid storage.toml; using default storage settings");
            Self::default()
        })
    }
}

/// What one [`StorageDb::run_maintenance`] pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    /// Path of the periodic snapshot made in this pass, if one was due.
    pub snapshot: Option<std::path::PathBuf>,
    /// Old snapshots deleted.
    pub snapshots_pruned: usize,
    /// Rows deleted by retention.
    pub retention: RetentionReport,
    /// Chat attachment files that no stored message names any more.
    pub attachments: AttachmentSweepReport,
}

fn newest_snapshot_age(dir: &Path, kind: SnapshotKind) -> Result<Option<Duration>> {
    let Some(newest) = list_snapshots(dir, kind)?.pop() else {
        return Ok(None);
    };
    let modified = std::fs::metadata(&newest)?.modified()?;
    Ok(Some(
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or(Duration::ZERO),
    ))
}

impl StorageDb {
    /// One maintenance pass: a periodic snapshot when one is due (taken before anything is
    /// deleted), snapshot pruning, retention, then space reclamation.
    pub async fn run_maintenance(&self, policy: &StoragePolicy) -> Result<MaintenanceReport> {
        let mut report = MaintenanceReport::default();
        let Some(db_path) = self.path().map(Path::to_path_buf) else {
            return Ok(report);
        };
        let dir = backups_dir(&db_path);
        let snapshots = &policy.snapshots;
        if snapshots.interval_hours > 0 {
            let interval = Duration::from_secs(snapshots.interval_hours.saturating_mul(3600));
            let due = match newest_snapshot_age(&dir, SnapshotKind::Auto)? {
                None => true,
                Some(age) => age >= interval,
            };
            if due {
                report.snapshot = Some(self.snapshot(SnapshotKind::Auto).await?);
            }
        }
        for (kind, keep) in [
            (SnapshotKind::Auto, snapshots.keep),
            (SnapshotKind::PreMigration, snapshots.pre_migration_keep),
            (SnapshotKind::PreRestore, snapshots.pre_restore_keep),
        ] {
            report.snapshots_pruned += prune_snapshots(&dir, kind, keep)?;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        report.retention = self.apply_retention(&policy.retention, now_ms).await?;
        // Files of messages that retention just deleted, or of deleted sessions. A failed sweep
        // is retried at the next pass; it must not stop space reclamation.
        if let Some(home) = db_path.parent() {
            match self
                .sweep_chat_attachments(&home.join("attachments"), ATTACHMENT_SWEEP_GRACE)
                .await
            {
                Ok(swept) => report.attachments = swept,
                Err(err) => warn!(%err, "chat attachment sweep failed"),
            }
        }
        self.reclaim_space().await?;
        Ok(report)
    }
}

/// Runs [`StorageDb::run_maintenance`] after [`FIRST_PASS_DELAY`] and then every
/// [`MAINTENANCE_TICK`], for as
/// long as the returned future is polled. Errors are logged, never fatal.
pub async fn run_maintenance_loop(db: StorageDb, policy: StoragePolicy) {
    // The first pass waits a little, so it does not compete with start-up work.
    let mut ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + FIRST_PASS_DELAY,
        MAINTENANCE_TICK,
    );
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        match db.run_maintenance(&policy).await {
            Ok(report) => {
                if report.snapshot.is_some()
                    || report.snapshots_pruned > 0
                    || report.retention.total() > 0
                    || report.attachments.files_deleted > 0
                {
                    info!(
                        snapshot = ?report.snapshot,
                        pruned = report.snapshots_pruned,
                        rows_deleted = report.retention.total(),
                        attachments_deleted = report.attachments.files_deleted,
                        "storage maintenance pass"
                    );
                }
            }
            Err(err) => warn!(%err, "storage maintenance pass failed"),
        }
    }
}
