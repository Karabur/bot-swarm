//! Async-safe SQLite connection wrapper, WAL setup, and idempotent schema migrations.

use crate::error::{Result, StorageError};
use crate::fs_perms;
use crate::repos::{
    AccessRepo, AuditRepo, BotsRepo, BrowserRepo, GroupChatRepo, McpServersRepo, PackagesRepo,
    ProjectsRepo, RecentFilesRepo, SandboxPolicyRepo, SessionsRepo, TelegramRepo, TokenUsageRepo,
    TriggersRepo, VaultSecretsRepo, WorkflowsRepo,
};
use rusqlite::{Connection, OpenFlags};
use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tracing::error;

type WriteJob = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

#[derive(Debug)]
struct StorageDbInner {
    path: Option<PathBuf>,
    write_tx: mpsc::UnboundedSender<WriteJob>,
    read_pool: Mutex<Vec<Connection>>,
    /// Set once [`StorageDb::run_migrations`] has succeeded on this handle.
    migrated: AtomicBool,
}

/// Async-safe handle to the local Bot Swarm SQLite database (`state.db`).
///
/// Writes are serialized on a dedicated background OS thread so `tokio` worker
/// threads never block and intra-process write contention never triggers `SQLITE_BUSY`.
/// For file-backed databases in WAL mode, concurrent reads run on `tokio::task::spawn_blocking`
/// using pooled read-only connections.
#[derive(Debug, Clone)]
pub struct StorageDb {
    inner: Arc<StorageDbInner>,
}

impl StorageDb {
    /// Opens (or creates) a file-backed SQLite database at `path` with WAL mode,
    /// foreign keys enabled, and a 5,000 ms busy timeout.
    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let path_for_open = path.clone();

        let (conn, write_tx) = tokio::task::spawn_blocking(move || -> Result<_> {
            if let Some(parent) = path_for_open.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            // Owner-only from the first byte; SQLite gives -wal/-shm the same mode.
            fs_perms::precreate_private_file(&path_for_open)?;
            let conn = open_writer_connection(&path_for_open)?;
            let tx = spawn_writer_thread(conn)?;
            // Pre-warm one read connection so WAL is initialized.
            let read_conn = open_reader_connection(&path_for_open)?;
            // Tighten files that an older build created with the default umask (review-3 F10).
            fs_perms::restrict_sqlite_files(&path_for_open)?;
            Ok((read_conn, tx))
        })
        .await??;

        Ok(Self {
            inner: Arc::new(StorageDbInner {
                path: Some(path),
                write_tx,
                read_pool: Mutex::new(vec![conn]),
                migrated: AtomicBool::new(false),
            }),
        })
    }

    /// Opens a file-backed SQLite database at `path` and immediately applies pending migrations.
    pub async fn open_and_migrate(path: impl Into<PathBuf>) -> Result<Self> {
        let db = Self::open(path).await?;
        db.run_migrations().await?;
        Ok(db)
    }

    /// Opens an isolated in-memory SQLite database (useful for lightweight unit tests).
    pub async fn open_in_memory() -> Result<Self> {
        let write_tx = tokio::task::spawn_blocking(|| -> Result<_> {
            let conn = Connection::open_in_memory()?;
            configure_common_pragmas(&conn)?;
            spawn_writer_thread(conn)
        })
        .await??;

        Ok(Self {
            inner: Arc::new(StorageDbInner {
                path: None,
                write_tx,
                read_pool: Mutex::new(Vec::new()),
                migrated: AtomicBool::new(false),
            }),
        })
    }

    /// Returns the filesystem path of the database, or `None` for an in-memory instance.
    pub fn path(&self) -> Option<&Path> {
        self.inner.path.as_deref()
    }

    /// Executes a blocking write operation on the dedicated SQLite writer thread.
    pub async fn write<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (resp_tx, resp_rx) = oneshot::channel();
        let job: WriteJob = Box::new(move |conn| {
            // A panic inside one job must not take down the writer thread: every
            // later write would then fail with `WorkerClosed` until restart.
            let result = match std::panic::catch_unwind(AssertUnwindSafe(|| f(conn))) {
                Ok(result) => result,
                Err(payload) => {
                    rollback_open_transaction(conn);
                    let message = panic_message(payload.as_ref());
                    error!(panic = %message, "sqlite write job panicked");
                    Err(StorageError::WriteJobPanicked(message))
                }
            };
            let _ = resp_tx.send(result);
        });

        self.inner
            .write_tx
            .send(job)
            .map_err(|_| StorageError::WorkerClosed)?;

        resp_rx.await.map_err(|_| StorageError::WorkerClosed)?
    }

    /// Executes a blocking read-only operation without blocking `tokio` worker threads.
    pub async fn read<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let Some(db_path) = self.inner.path.clone() else {
            return self.write(move |conn| f(conn)).await;
        };

        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || -> Result<T> {
            let conn = take_or_open_reader(&inner, &db_path)?;
            let res = f(&conn);
            return_reader(&inner, conn);
            res
        })
        .await?
    }

    /// Applies any unapplied schema migrations in ascending version order (idempotent).
    ///
    /// Fails when the database was written by a newer build, when an applied migration
    /// was edited, or when the live tables lack columns the migrations define. See
    /// [`crate::migrate`] for the rules.
    pub async fn run_migrations(&self) -> Result<()> {
        // An existing database gets a snapshot before migrations change it (review-3 F3).
        if self.path().is_some() {
            let needs_backup = self
                .write(|conn| {
                    let pending = crate::migrate::pending_versions(conn)?;
                    // A fresh database (nothing applied yet) has nothing to save.
                    Ok(!pending.is_empty() && pending.len() < crate::migrate::MIGRATIONS.len())
                })
                .await?;
            if needs_backup {
                let snapshot = self
                    .snapshot(crate::backup::SnapshotKind::PreMigration)
                    .await?;
                tracing::info!(path = %snapshot.display(), "saved state.db before migrating");
                if let Some(dir) = snapshot.parent() {
                    let keep = crate::maintenance::SnapshotPolicy::default().pre_migration_keep;
                    crate::backup::prune_snapshots(
                        dir,
                        crate::backup::SnapshotKind::PreMigration,
                        keep,
                    )?;
                }
            }
        }
        self.write(crate::migrate::apply_migrations).await?;
        self.inner.migrated.store(true, Ordering::Release);
        Ok(())
    }

    /// Applies pending migrations unless they already ran on this handle.
    ///
    /// Use this from repositories that may receive a handle which was opened without
    /// [`StorageDb::open_and_migrate`] (for example an in-memory test database). Every
    /// table is still created only by the versioned migration runner.
    pub async fn ensure_migrated(&self) -> Result<()> {
        if self.inner.migrated.load(Ordering::Acquire) {
            return Ok(());
        }
        self.run_migrations().await
    }

    /// Returns a handle to the `projects` repository.
    pub fn projects(&self) -> ProjectsRepo {
        ProjectsRepo::new(self.clone())
    }

    /// Returns a handle to the `bots` repository.
    pub fn bots(&self) -> BotsRepo {
        BotsRepo::new(self.clone())
    }

    /// Returns a handle to the `sessions` and `session_events` repository.
    pub fn sessions(&self) -> SessionsRepo {
        SessionsRepo::new(self.clone())
    }

    /// Returns a handle to the `group_messages` and `peer_sync_cursors` repository.
    pub fn group_chat(&self) -> GroupChatRepo {
        GroupChatRepo::new(self.clone())
    }

    /// Returns a handle to the `timer_cursors`, `workflow_runs`, and `workflow_steps` repository.
    pub fn workflows(&self) -> WorkflowsRepo {
        WorkflowsRepo::new(self.clone())
    }

    /// Returns a handle to the `trigger_cooldowns` and `trigger_deliveries` repository.
    pub fn triggers(&self) -> TriggersRepo {
        TriggersRepo::new(self.clone())
    }

    /// Returns a handle to the `plugin_kv`, `package_snapshots`, and `change_requests` repository.
    pub fn packages(&self) -> PackagesRepo {
        PackagesRepo::new(self.clone())
    }

    /// Returns a handle to the `audit_logs` repository.
    pub fn audit(&self) -> AuditRepo {
        AuditRepo::new(self.clone())
    }

    /// Returns a handle to the sandbox deny-list and sandbox-settings repository.
    pub fn sandbox_policy(&self) -> SandboxPolicyRepo {
        SandboxPolicyRepo::new(self.clone())
    }

    /// Returns a handle to the access-request and access-grant repository.
    pub fn access(&self) -> AccessRepo {
        AccessRepo::new(self.clone())
    }

    /// Returns a handle to the per-turn `token_usage` repository.
    pub fn token_usage(&self) -> TokenUsageRepo {
        TokenUsageRepo::new(self.clone())
    }

    /// Returns a handle to the metadata of the vault secrets that Bots may use.
    pub fn vault_secrets(&self) -> VaultSecretsRepo {
        VaultSecretsRepo::new(self.clone())
    }

    /// Returns a handle to the sandboxed browser settings, profiles, secret providers, and
    /// takeover requests repository.
    pub fn browser(&self) -> BrowserRepo {
        BrowserRepo::new(self.clone())
    }

    /// Returns a handle to the `recent_files` repository.
    pub fn recent_files(&self) -> RecentFilesRepo {
        RecentFilesRepo::new(self.clone())
    }

    /// Returns a handle to the managed external MCP servers & approval requests repository.
    pub fn mcp_servers(&self) -> McpServersRepo {
        McpServersRepo::new(self.clone())
    }

    /// Returns a handle to the Telegram adapter repository.
    pub fn telegram(&self) -> TelegramRepo {
        TelegramRepo::new(self.clone())
    }
}

fn configure_common_pragmas(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(())
}

fn open_writer_connection(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let open = || -> Result<Connection> {
        let conn = Connection::open_with_flags(path, flags)?;
        // A new, empty database gets incremental vacuum before any table exists, so
        // retention can give space back without a full VACUUM (review-3 F9).
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        if page_count == 0 {
            conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
        }
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        // Refuse to run on a damaged file instead of failing later, row by row (review-3 F3).
        crate::backup::quick_check(&conn, path)?;
        Ok(conn)
    };
    open().map_err(|err| match err {
        StorageError::Sqlite(rusqlite::Error::SqliteFailure(code, message))
            if matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ) =>
        {
            StorageError::Corrupt {
                path: path.to_path_buf(),
                details: message.unwrap_or_else(|| code.to_string()),
            }
        }
        other => other,
    })
}

fn open_reader_connection(path: &Path) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA query_only = ON;",
    )?;
    Ok(conn)
}

fn take_or_open_reader(inner: &StorageDbInner, path: &Path) -> Result<Connection> {
    if let Ok(mut pool) = inner.read_pool.lock() {
        if let Some(conn) = pool.pop() {
            return Ok(conn);
        }
    }
    open_reader_connection(path)
}

fn return_reader(inner: &StorageDbInner, conn: Connection) {
    const MAX_POOLED_READERS: usize = 8;
    if let Ok(mut pool) = inner.read_pool.lock() {
        if pool.len() < MAX_POOLED_READERS {
            pool.push(conn);
        }
    }
}

/// Rolls back a transaction that a panicking write job left open.
///
/// A `rusqlite::Transaction` rolls back on drop during unwinding, but a job that
/// ran `BEGIN` by hand would otherwise leave the shared writer connection inside
/// a transaction that every later job would silently join.
fn rollback_open_transaction(conn: &Connection) {
    if !conn.is_autocommit() {
        if let Err(err) = conn.execute_batch("ROLLBACK") {
            error!(%err, "failed to roll back after a panicking write job");
        }
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn spawn_writer_thread(mut conn: Connection) -> Result<mpsc::UnboundedSender<WriteJob>> {
    let (tx, mut rx) = mpsc::unbounded_channel::<WriteJob>();
    std::thread::Builder::new()
        .name("bs-storage-writer".to_owned())
        .spawn(move || {
            while let Some(job) = rx.blocking_recv() {
                // Jobs built by `StorageDb::write` catch their own panics; this
                // outer guard keeps the thread alive for any other job as well.
                if std::panic::catch_unwind(AssertUnwindSafe(|| job(&mut conn))).is_err() {
                    rollback_open_transaction(&conn);
                }
            }
        })?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn panicking_write_job_returns_error_and_writer_survives() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = StorageDb::open_and_migrate(dir.path().join("state.db"))
            .await
            .expect("open db");

        let err = db
            .write(|conn| -> Result<()> {
                conn.execute_batch("BEGIN; CREATE TABLE panic_probe (x INTEGER);")?;
                panic!("boom in write job");
            })
            .await
            .expect_err("panicking job must return an error");
        assert!(
            matches!(&err, StorageError::WriteJobPanicked(msg) if msg.contains("boom")),
            "unexpected error: {err:?}"
        );

        // The writer thread is still alive and the half-done transaction was rolled back.
        let tables: i64 = db
            .write(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'panic_probe'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .expect("writer still works after a panic");
        assert_eq!(tables, 0);
        assert!(db
            .write(|conn| Ok(conn.is_autocommit()))
            .await
            .expect("autocommit check"));
    }
}
