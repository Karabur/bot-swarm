//! `bot-swarm-daemon backup` and `bot-swarm-daemon restore` (review-3 F3).
//!
//! `backup` makes a consistent snapshot of `state.db` with `VACUUM INTO`. It works while
//! the daemon or the desktop app runs, because it only reads.
//!
//! `restore` replaces `state.db` with a snapshot. It takes the home lock, so it refuses
//! to run while the daemon or the desktop app owns the home. The replaced database is
//! kept in `<home>/backups/`.

use anyhow::{bail, Context, Result};
use bs_storage::backup::{backups_dir, list_snapshots, verify_snapshot};
use bs_storage::{restore_database, AppPaths, HomeLock, SnapshotKind, StorageDb};
use clap::Args;
use std::path::{Path, PathBuf};

#[derive(Debug, Args)]
pub struct BackupArgs {
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long)]
    pub home: Option<PathBuf>,
    /// Write the snapshot here (must not exist). Default: `<home>/backups/state-manual-<time>.db`.
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// List the snapshots in `<home>/backups/` instead of making one.
    #[arg(long)]
    pub list: bool,
}

#[derive(Debug, Args)]
pub struct RestoreArgs {
    /// Snapshot file to restore (for example one from `<home>/backups/`).
    pub snapshot: PathBuf,
    /// Override Bot Swarm home directory (defaults to `$BOT_SWARM_HOME` or `~/.bot-swarm`).
    #[arg(long)]
    pub home: Option<PathBuf>,
}

/// Runs `backup` against the home `home` and returns what to print.
pub async fn run_backup(home: &Path, args: &BackupArgs) -> Result<String> {
    let paths = AppPaths::new(home);
    let db_path = paths.state_db_path();
    if args.list {
        let dir = backups_dir(&db_path);
        let mut lines = Vec::new();
        for kind in [
            SnapshotKind::Manual,
            SnapshotKind::Auto,
            SnapshotKind::PreMigration,
            SnapshotKind::PreRestore,
        ] {
            for path in list_snapshots(&dir, kind)? {
                lines.push(path.display().to_string());
            }
        }
        if lines.is_empty() {
            return Ok(format!("No snapshots in {}", dir.display()));
        }
        lines.sort();
        return Ok(lines.join("\n"));
    }
    if !db_path.exists() {
        bail!(
            "no node state at {} (Bot Swarm has never run here)",
            db_path.display()
        );
    }
    // Open without migrating: a backup must not change the database.
    let db = StorageDb::open(&db_path)
        .await
        .with_context(|| format!("cannot open {}", db_path.display()))?;
    let out = match &args.out {
        Some(out) => db.snapshot_to(out.clone()).await?,
        None => db.snapshot(SnapshotKind::Manual).await?,
    };
    Ok(format!("Saved a snapshot of state.db to {}", out.display()))
}

/// Runs `restore` against the home `home` and returns what to print.
pub async fn run_restore(home: &Path, args: &RestoreArgs) -> Result<String> {
    let paths = AppPaths::new(home);
    verify_snapshot(&args.snapshot)
        .with_context(|| format!("{} cannot be restored", args.snapshot.display()))?;
    let lock = HomeLock::acquire(paths.home_dir())
        .context("stop the daemon and the desktop app before a restore")?;
    let report = restore_database(&lock, &paths.state_db_path(), &args.snapshot).await?;
    let mut out = format!(
        "Restored {} from {} (schema version {})",
        paths.state_db_path().display(),
        args.snapshot.display(),
        report.snapshot_version
    );
    if let Some(saved) = report.previous_saved_to {
        out.push_str(&format!(
            "\nThe replaced database was saved to {}",
            saved.display()
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn backup_then_restore_round_trip_and_restore_needs_the_lock() -> Result<()> {
        let tmp = TempDir::new()?;
        let home = tmp.path().join("home");
        let paths = AppPaths::new(&home);
        paths.ensure_base_dirs().await?;
        let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
        drop(db);

        let out = tmp.path().join("snap.db");
        let printed = run_backup(
            &home,
            &BackupArgs {
                home: None,
                out: Some(out.clone()),
                list: false,
            },
        )
        .await?;
        assert!(printed.contains("snap.db"), "{printed}");

        // While an owner holds the home, restore is refused.
        let owner = HomeLock::acquire(&home)?;
        let args = RestoreArgs {
            snapshot: out.clone(),
            home: None,
        };
        let err = run_restore(&home, &args)
            .await
            .expect_err("restore under a live owner must fail");
        assert!(format!("{err:#}").contains("already owns"), "{err:#}");
        drop(owner);

        let printed = run_restore(&home, &args).await?;
        assert!(printed.contains("Restored"), "{printed}");
        assert!(printed.contains("replaced database was saved"), "{printed}");
        Ok(())
    }
}
