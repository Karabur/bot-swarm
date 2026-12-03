//! Integrity check, snapshots, and restore of `state.db` (review-3 F3).
//!
//! - Every [`StorageDb::open`] runs `PRAGMA quick_check` and refuses a corrupt file
//!   with [`StorageError::Corrupt`], which tells the user how to restore.
//! - Snapshots are consistent copies made with `VACUUM INTO` from a separate read-only
//!   connection, so writers are not blocked. They live in `<home>/backups/` with mode
//!   `0600` and the name `state-<kind>-<UTC timestamp>.db`:
//!   - `auto`: periodic, made by the storage maintenance task ([`crate::maintenance`]);
//!   - `pre-migration`: made before pending migrations run on an existing database;
//!   - `pre-restore`: the database that a restore replaced;
//!   - `manual`: `bot-swarm-daemon backup`.
//!
//!   Each kind keeps its own newest N files (see [`crate::maintenance::StoragePolicy`]);
//!   `manual` snapshots are never pruned.
//! - [`restore_database`] replaces `state.db` from a snapshot. It needs the
//!   [`HomeLock`], so it cannot run under a live desktop app or daemon.

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use crate::fs_perms;
use crate::home_lock::HomeLock;
use crate::migrate::latest_schema_version;
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};

/// Directory of snapshots for the database at `db_path` (`<home>/backups`).
pub fn backups_dir(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .map_or_else(|| PathBuf::from("backups"), |parent| parent.join("backups"))
}

/// Kind of snapshot; part of the file name and the unit of pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    /// Periodic snapshot made by the maintenance task.
    Auto,
    /// Made before migrations change an existing database.
    PreMigration,
    /// The database that a restore replaced.
    PreRestore,
    /// Asked for by the user (`bot-swarm-daemon backup`); never pruned.
    Manual,
}

impl SnapshotKind {
    /// Name used in snapshot file names.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::PreMigration => "pre-migration",
            Self::PreRestore => "pre-restore",
            Self::Manual => "manual",
        }
    }

    fn prefix(self) -> String {
        format!("state-{}-", self.as_str())
    }
}

/// Runs `PRAGMA quick_check` on `conn`. `Ok(())` when SQLite reports `ok`.
pub(crate) fn quick_check(conn: &Connection, path: &Path) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA quick_check")?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if rows.len() == 1 && rows[0] == "ok" {
        return Ok(());
    }
    let mut details = rows.into_iter().take(5).collect::<Vec<_>>().join("; ");
    if details.is_empty() {
        details = "no result".to_owned();
    }
    Err(StorageError::Corrupt {
        path: path.to_path_buf(),
        details,
    })
}

/// Opens `path` read-only and checks it (integrity and schema version) without
/// changing it. Use it on a snapshot before a restore.
pub fn verify_snapshot(path: &Path) -> Result<i64> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    quick_check(&conn, path)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > latest_schema_version() {
        return Err(StorageError::SchemaTooNew {
            db_version: version,
            supported_version: latest_schema_version(),
        });
    }
    let has_migrations: bool = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)?;
    if !has_migrations {
        return Err(StorageError::InvalidArgument(format!(
            "{} is not a Bot Swarm state database",
            path.display()
        )));
    }
    Ok(version)
}

/// Writes a consistent copy of the database at `src` to `dest` with `VACUUM INTO`.
/// `dest` must not exist. The copy is created `0600` and checked before it is kept.
pub(crate) fn vacuum_into(src: &Path, dest: &Path) -> Result<()> {
    if dest.exists() {
        return Err(StorageError::InvalidArgument(format!(
            "{} already exists",
            dest.display()
        )));
    }
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs_perms::create_private_dir_all(parent)?;
        }
    }
    // VACUUM INTO accepts an existing empty file and keeps its mode.
    fs_perms::precreate_private_file(dest)?;
    let result = (|| -> Result<()> {
        // Read-write without CREATE: a read-only connection would attach the INTO
        // target read-only too. VACUUM INTO only reads the source, so WAL writers on
        // other connections keep going.
        let conn = Connection::open_with_flags(
            src,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute("VACUUM INTO ?1", [dest.to_string_lossy().as_ref()])?;
        drop(conn);
        // The copy inherits WAL mode; make it a self-contained single file that opens
        // read-only without -wal/-shm side files.
        let copy = Connection::open(dest)?;
        copy.pragma_update(None, "journal_mode", "DELETE")?;
        drop(copy);
        fs_perms::restrict_file(dest)?;
        verify_snapshot(dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

fn snapshot_file_name(kind: SnapshotKind) -> String {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ");
    format!("{}{stamp}.db", kind.prefix())
}

/// Snapshot files of `kind` in `dir`, oldest first.
pub fn list_snapshots(dir: &Path, kind: SnapshotKind) -> Result<Vec<PathBuf>> {
    let prefix = kind.prefix();
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(&prefix) && name.ends_with(".db") {
            out.push(entry.path());
        }
    }
    // The UTC timestamp in the name sorts in time order.
    out.sort();
    Ok(out)
}

/// Deletes the oldest snapshots of `kind` so at most `keep` remain. Returns how many
/// were deleted. `Manual` snapshots are never deleted.
pub fn prune_snapshots(dir: &Path, kind: SnapshotKind, keep: usize) -> Result<usize> {
    if kind == SnapshotKind::Manual {
        return Ok(0);
    }
    let snapshots = list_snapshots(dir, kind)?;
    let excess = snapshots.len().saturating_sub(keep);
    for path in &snapshots[..excess] {
        std::fs::remove_file(path)?;
    }
    Ok(excess)
}

impl StorageDb {
    /// Runs `PRAGMA quick_check` on the live database.
    pub async fn quick_check(&self) -> Result<()> {
        let path = self.path().map(Path::to_path_buf).unwrap_or_default();
        self.read(move |conn| quick_check(conn, &path)).await
    }

    /// Writes a consistent copy of the database to `dest` (which must not exist).
    /// Writers keep running while the copy is made.
    pub async fn snapshot_to(&self, dest: impl Into<PathBuf>) -> Result<PathBuf> {
        let src = self.path().map(Path::to_path_buf).ok_or_else(|| {
            StorageError::InvalidArgument("an in-memory database has no snapshot".to_owned())
        })?;
        let dest = dest.into();
        let out = dest.clone();
        tokio::task::spawn_blocking(move || vacuum_into(&src, &dest)).await??;
        Ok(out)
    }

    /// Writes a snapshot of `kind` into the backups directory and returns its path.
    pub async fn snapshot(&self, kind: SnapshotKind) -> Result<PathBuf> {
        let src = self.path().ok_or_else(|| {
            StorageError::InvalidArgument("an in-memory database has no snapshot".to_owned())
        })?;
        let dest = backups_dir(src).join(snapshot_file_name(kind));
        self.snapshot_to(dest).await
    }
}

/// What [`restore_database`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// Schema version of the restored snapshot before migrations.
    pub snapshot_version: i64,
    /// Where the replaced database was saved, if there was one.
    pub previous_saved_to: Option<PathBuf>,
}

/// Replaces the database at `db_path` with the snapshot at `source`.
///
/// The caller must hold the home's [`HomeLock`], so no desktop app or daemon is using
/// the database. The snapshot is checked first. The replaced database is saved as a
/// `pre-restore` snapshot (or, when it is too damaged for `VACUUM INTO`, its raw files
/// are moved into `backups/corrupt-<timestamp>/`). Then the snapshot is copied in with
/// mode `0600` and migrated to this build's schema.
pub async fn restore_database(
    _lock: &HomeLock,
    db_path: &Path,
    source: &Path,
) -> Result<RestoreReport> {
    let final_path = db_path.to_path_buf();
    let db_path = db_path.to_path_buf();
    let source = source.to_path_buf();
    let report = tokio::task::spawn_blocking(move || -> Result<RestoreReport> {
        let snapshot_version = verify_snapshot(&source)?;
        let backups = backups_dir(&db_path);
        fs_perms::create_private_dir_all(&backups)?;

        let previous_saved_to = if db_path.exists() {
            let dest = backups.join(snapshot_file_name(SnapshotKind::PreRestore));
            match vacuum_into(&db_path, &dest) {
                Ok(()) => Some(dest),
                Err(err) => {
                    tracing::warn!(%err, "cannot snapshot the replaced state.db; moving its files aside");
                    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ");
                    let aside = backups.join(format!("corrupt-{stamp}"));
                    fs_perms::create_private_dir_all(&aside)?;
                    for file in fs_perms::sqlite_files(&db_path) {
                        if let Some(name) = file.file_name() {
                            if file.exists() {
                                std::fs::rename(&file, aside.join(name))?;
                            }
                        }
                    }
                    Some(aside)
                }
            }
        } else {
            None
        };

        let mut tmp_name = db_path.as_os_str().to_owned();
        tmp_name.push(".restore-tmp");
        let tmp = PathBuf::from(tmp_name);
        let _ = std::fs::remove_file(&tmp);
        fs_perms::precreate_private_file(&tmp)?;
        std::fs::copy(&source, &tmp)?;
        fs_perms::restrict_file(&tmp)?;
        std::fs::File::open(&tmp)?.sync_all()?;
        // The old WAL and shared-memory files belong to the replaced database.
        for side in &fs_perms::sqlite_files(&db_path)[1..] {
            match std::fs::remove_file(side) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        std::fs::rename(&tmp, &db_path)?;
        Ok(RestoreReport {
            snapshot_version,
            previous_saved_to,
        })
    })
    .await??;

    // Bring the restored schema up to this build and check it end to end.
    let db = StorageDb::open_and_migrate(final_path).await?;
    db.quick_check().await?;
    Ok(report)
}
