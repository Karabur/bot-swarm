//! Versioned schema migrations with checksums, a schema-version handshake and a
//! startup check of the live table shapes (review-3 F7).
//!
//! # Rules for migrations
//!
//! - A migration that has shipped is immutable. The runner records a SHA-256 of
//!   each applied script in `schema_migrations.checksum` and refuses to start when
//!   the embedded script no longer matches (edit drift).
//! - Databases written before checksums existed get the checksums of the current
//!   scripts recorded on their first run of this code (trust on first use). Git
//!   history shows `001`–`013` unchanged since they were added, so they get the same
//!   strict check as later migrations.
//! - `PRAGMA user_version` holds the highest migration version applied. A binary that
//!   finds a newer schema (a higher `user_version`, or an applied version it does not
//!   know) refuses to run instead of writing against a shape it does not understand.
//! - Migrations after [`LAST_LEGACY_IF_NOT_EXISTS_VERSION`] must use plain
//!   `CREATE TABLE` / `CREATE INDEX` and `ALTER TABLE`, never `IF NOT EXISTS`, so a
//!   leftover table with a different shape fails loudly instead of surviving.
//! - After migrating, every table and column of a fresh schema must exist in the live
//!   database, otherwise startup fails with [`StorageError::SchemaMismatch`].

use crate::error::{Result, StorageError};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use tracing::{debug, info, warn};

/// Embedded migration scripts in ascending version order.
pub(crate) const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("migrations/001_initial.sql")),
    (2, include_str!("migrations/002_federation.sql")),
    (3, include_str!("migrations/003_sandbox_policy.sql")),
    (4, include_str!("migrations/004_access_requests.sql")),
    (5, include_str!("migrations/005_vault_secrets.sql")),
    (6, include_str!("migrations/006_token_usage.sql")),
    (7, include_str!("migrations/007_node_clock.sql")),
    (8, include_str!("migrations/008_group_message_frontier.sql")),
    (9, include_str!("migrations/009_group_message_holds.sql")),
    (10, include_str!("migrations/010_group_message_sigs.sql")),
    (
        11,
        include_str!("migrations/011_group_chat_channel_state.sql"),
    ),
    (12, include_str!("migrations/012_pending_chat_turns.sql")),
    (13, include_str!("migrations/013_workflow_run_lease.sql")),
    (14, include_str!("migrations/014_trigger_dedupe.sql")),
    (15, include_str!("migrations/015_package_reviews.sql")),
    (16, include_str!("migrations/016_finished_chats.sql")),
    (17, include_str!("migrations/017_recent_files.sql")),
    (
        18,
        include_str!("migrations/018_browser_and_secret_providers.sql"),
    ),
    (19, include_str!("migrations/019_mcp_servers.sql")),
    (20, include_str!("migrations/020_telegram_adapter.sql")),
];

/// The last migration allowed to use `CREATE ... IF NOT EXISTS`.
pub const LAST_LEGACY_IF_NOT_EXISTS_VERSION: i64 = 13;

/// Highest schema version this binary knows.
pub fn latest_schema_version() -> i64 {
    MIGRATIONS.last().map_or(0, |(version, _)| *version)
}

/// Hex SHA-256 of a migration script. Line endings are normalized so a checkout
/// with CRLF conversion does not look like an edit.
pub fn migration_checksum(sql: &str) -> String {
    let normalized = sql.replace("\r\n", "\n");
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

/// Versions that the next [`apply_migrations`] call would apply.
pub fn pending_versions(conn: &Connection) -> Result<Vec<i64>> {
    let has_table: bool = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !has_table {
        return Ok(MIGRATIONS.iter().map(|(version, _)| *version).collect());
    }
    let mut stmt = conn.prepare("SELECT version FROM schema_migrations")?;
    let applied = stmt
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    Ok(MIGRATIONS
        .iter()
        .map(|(version, _)| *version)
        .filter(|version| !applied.contains(version))
        .collect())
}

/// Applies pending migrations in one immediate transaction, after checking the
/// schema-version handshake and the checksums of applied migrations.
pub(crate) fn apply_migrations(conn: &mut Connection) -> Result<()> {
    let supported = latest_schema_version();
    // IMMEDIATE takes the write lock up front, so two processes that start at the
    // same time run the migrations one after the other.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let user_version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if user_version > supported {
        return Err(StorageError::SchemaTooNew {
            db_version: user_version,
            supported_version: supported,
        });
    }

    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at_ms INTEGER NOT NULL,
            checksum TEXT
        );",
    )?;
    if !table_columns(&tx, "schema_migrations")?.contains("checksum") {
        tx.execute_batch("ALTER TABLE schema_migrations ADD COLUMN checksum TEXT;")?;
    }

    let applied: BTreeMap<i64, Option<String>> = {
        let mut stmt = tx.prepare("SELECT version, checksum FROM schema_migrations")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        rows.collect::<std::result::Result<_, _>>()?
    };

    if let Some((&newest, _)) = applied.last_key_value() {
        if newest > supported {
            return Err(StorageError::SchemaTooNew {
                db_version: newest,
                supported_version: supported,
            });
        }
    }
    for version in applied.keys() {
        if !MIGRATIONS.iter().any(|(known, _)| known == version) {
            return Err(StorageError::SchemaMismatch(format!(
                "schema_migrations records version {version}, which this build does not know"
            )));
        }
    }

    let now_ms = Utc::now().timestamp_millis();
    for &(version, sql) in MIGRATIONS {
        let expected = migration_checksum(sql);
        match applied.get(&version) {
            Some(Some(recorded)) => {
                if *recorded != expected {
                    return Err(StorageError::MigrationChecksumMismatch {
                        version,
                        recorded: recorded.clone(),
                        expected,
                    });
                }
            }
            Some(None) => {
                // Applied by a build without checksums: trust on first use.
                tx.execute(
                    "UPDATE schema_migrations SET checksum = ?2 WHERE version = ?1",
                    params![version, expected],
                )?;
            }
            None => {
                debug!(migration_version = version, "applying sqlite migration");
                tx.execute_batch(sql)?;
                tx.execute(
                    "INSERT INTO schema_migrations (version, applied_at_ms, checksum)
                     VALUES (?1, ?2, ?3)",
                    params![version, now_ms, expected],
                )?;
            }
        }
    }

    tx.pragma_update(None, "user_version", supported)?;
    validate_schema_shape(&tx)?;
    tx.commit()?;
    if applied.len() < MIGRATIONS.len() {
        info!(schema_version = supported, "sqlite schema migrated");
    }
    Ok(())
}

type SchemaShape = BTreeMap<String, BTreeSet<String>>;

fn table_columns(conn: &Connection, table: &str) -> Result<BTreeSet<String>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let columns = stmt
        .query_map([table], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<BTreeSet<_>, _>>()?;
    Ok(columns)
}

fn schema_shape(conn: &Connection) -> Result<SchemaShape> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != 'schema_migrations'",
    )?;
    let tables = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut shape = SchemaShape::new();
    for table in tables {
        let columns = table_columns(conn, &table)?;
        shape.insert(table, columns);
    }
    Ok(shape)
}

/// The tables and columns a fresh database gets from the embedded migrations.
fn reference_shape() -> Result<&'static SchemaShape> {
    static REFERENCE: OnceLock<std::result::Result<SchemaShape, String>> = OnceLock::new();
    let reference = REFERENCE.get_or_init(|| {
        let build = || -> Result<SchemaShape> {
            let conn = Connection::open_in_memory()?;
            for (_, sql) in MIGRATIONS {
                conn.execute_batch(sql)?;
            }
            schema_shape(&conn)
        };
        build().map_err(|err| err.to_string())
    });
    reference
        .as_ref()
        .map_err(|err| StorageError::SchemaMismatch(format!("reference schema failed: {err}")))
}

/// Fails when the live database lacks a table or column that the migrations define.
/// That happens when a legacy table created ad hoc survived a `CREATE TABLE IF NOT
/// EXISTS` with a different shape. Extra tables or columns only log a warning.
fn validate_schema_shape(conn: &Connection) -> Result<()> {
    let reference = reference_shape()?;
    let live = schema_shape(conn)?;
    let mut missing = Vec::new();
    for (table, columns) in reference {
        match live.get(table) {
            None => missing.push(format!("table {table}")),
            Some(live_columns) => {
                for column in columns.difference(live_columns) {
                    missing.push(format!("column {table}.{column}"));
                }
                for column in live_columns.difference(columns) {
                    warn!(
                        table,
                        column, "state.db has a column the migrations do not define"
                    );
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err(StorageError::SchemaMismatch(format!(
            "state.db is missing {}",
            missing.join(", ")
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrated() -> Connection {
        let mut conn = Connection::open_in_memory().expect("open");
        apply_migrations(&mut conn).expect("migrate");
        conn
    }

    #[test]
    fn versions_are_contiguous_and_ascending() {
        for (index, (version, _)) in MIGRATIONS.iter().enumerate() {
            assert_eq!(*version, i64::try_from(index).expect("index") + 1);
        }
    }

    #[test]
    fn new_migrations_do_not_use_if_not_exists() {
        for (version, sql) in MIGRATIONS {
            if *version > LAST_LEGACY_IF_NOT_EXISTS_VERSION {
                assert!(
                    !sql.to_ascii_uppercase().contains("IF NOT EXISTS"),
                    "migration {version} must use plain CREATE TABLE/INDEX"
                );
            }
        }
    }

    #[test]
    fn fresh_database_records_checksums_and_user_version() {
        let conn = migrated();
        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .expect("user_version");
        assert_eq!(user_version, latest_schema_version());
        let missing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE checksum IS NULL",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(missing, 0);
    }

    #[test]
    fn legacy_rows_without_checksum_are_backfilled() {
        let mut conn = migrated();
        conn.execute_batch(
            "UPDATE schema_migrations SET checksum = NULL;
             PRAGMA user_version = 0;",
        )
        .expect("simulate pre-checksum db");
        apply_migrations(&mut conn).expect("re-run");
        let recorded: String = conn
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version = 1",
                [],
                |row| row.get(0),
            )
            .expect("checksum");
        assert_eq!(recorded, migration_checksum(MIGRATIONS[0].1));
    }

    #[test]
    fn pre_checksum_schema_migrations_table_gets_the_column() {
        let mut conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(MIGRATIONS[0].1).expect("001");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, 0)",
            [],
        )
        .expect("record 001");
        apply_migrations(&mut conn).expect("migrate");
        assert!(pending_versions(&conn).expect("pending").is_empty());
    }

    #[test]
    fn edited_migration_is_detected() {
        let mut conn = migrated();
        conn.execute(
            "UPDATE schema_migrations SET checksum = 'deadbeef' WHERE version = 3",
            [],
        )
        .expect("tamper");
        let err = apply_migrations(&mut conn).expect_err("drift must fail");
        assert!(
            matches!(
                err,
                StorageError::MigrationChecksumMismatch { version: 3, .. }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn newer_schema_is_refused() {
        let mut conn = migrated();
        let newer = latest_schema_version() + 1;
        conn.pragma_update(None, "user_version", newer)
            .expect("bump user_version");
        let err = apply_migrations(&mut conn).expect_err("newer schema must fail");
        assert!(
            matches!(err, StorageError::SchemaTooNew { db_version, .. } if db_version == newer),
            "{err:?}"
        );

        // Same when only schema_migrations knows about the newer version.
        let mut conn = migrated();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms, checksum) VALUES (?1, 0, 'x')",
            [newer],
        )
        .expect("record newer");
        let err = apply_migrations(&mut conn).expect_err("newer schema must fail");
        assert!(matches!(err, StorageError::SchemaTooNew { .. }), "{err:?}");
    }

    #[test]
    fn legacy_table_with_missing_column_fails_validation() {
        let mut conn = Connection::open_in_memory().expect("open");
        // A table left behind by an old build, without columns that 001 defines.
        conn.execute_batch("CREATE TABLE projects (project_id TEXT PRIMARY KEY);")
            .expect("legacy table");
        let err = apply_migrations(&mut conn).expect_err("shape mismatch must fail");
        assert!(
            matches!(&err, StorageError::SchemaMismatch(msg) if msg.contains("projects.")),
            "{err:?}"
        );
    }
}
