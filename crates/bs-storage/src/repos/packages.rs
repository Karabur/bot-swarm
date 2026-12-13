//! Repository for `plugin_kv`, `package_snapshots`, `change_requests` and `package_reviews`
//! tables.

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use bs_proto::{BotId, ChangeReqId, SessionId};
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Persisted key-value entry in `plugin_kv`.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginKvRecord {
    pub plugin_id: String,
    pub key: String,
    pub value: serde_json::Value,
    pub updated_at_ms: i64,
}

/// Limits on the `plugin_kv` entries of one plugin, checked on every quota-aware write
/// ([`PackagesRepo::upsert_plugin_kv_within`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginKvQuota {
    /// Most bytes one key may have.
    pub max_key_bytes: usize,
    /// Most bytes one value (as JSON) may have.
    pub max_value_bytes: usize,
    /// Most keys one plugin may store.
    pub max_keys: u64,
    /// Most bytes (keys plus JSON values) one plugin may store in all.
    pub max_total_bytes: u64,
}

impl Default for PluginKvQuota {
    fn default() -> Self {
        Self {
            max_key_bytes: 512,
            max_value_bytes: 256 * 1024,
            max_keys: 10_000,
            max_total_bytes: 16 * 1024 * 1024,
        }
    }
}

impl PluginKvQuota {
    /// Checks the size of one entry (key and JSON value) against the per-entry limits.
    pub fn check_entry(&self, key: &str, value_json_len: usize) -> Result<()> {
        if key.len() > self.max_key_bytes {
            return Err(StorageError::QuotaExceeded(format!(
                "a plugin KV key may have at most {} bytes",
                self.max_key_bytes
            )));
        }
        if value_json_len > self.max_value_bytes {
            return Err(StorageError::QuotaExceeded(format!(
                "a plugin KV value may have at most {} bytes",
                self.max_value_bytes
            )));
        }
        Ok(())
    }

    /// Checks the totals of a plugin after a write: `keys` entries holding `bytes` bytes.
    pub fn check_totals(&self, keys: u64, bytes: u64) -> Result<()> {
        if keys > self.max_keys {
            return Err(StorageError::QuotaExceeded(format!(
                "a plugin may store at most {} KV keys",
                self.max_keys
            )));
        }
        if bytes > self.max_total_bytes {
            return Err(StorageError::QuotaExceeded(format!(
                "a plugin may store at most {} bytes of KV data",
                self.max_total_bytes
            )));
        }
        Ok(())
    }
}

/// Persisted rollback snapshot in `package_snapshots`.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageSnapshotRecord {
    pub snapshot_id: String,
    pub package_id: String,
    pub archive_blob: Vec<u8>,
    pub plugin_kv: serde_json::Value,
    pub base_upstream_rev: Option<String>,
    pub created_at_ms: i64,
}

/// Lifecycle status of a deterministic `SEC-U1` self-update change request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeRequestStatus {
    Pending,
    Approved,
    Rejected,
    Applied,
    Cancelled,
}

impl ChangeRequestStatus {
    /// Returns the canonical snake_case string stored in SQLite.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Applied => "applied",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for ChangeRequestStatus {
    type Err = StorageError;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            "applied" => Ok(Self::Applied),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(StorageError::InvalidPersistedValue {
                field: "change_requests.status",
                value: other.to_owned(),
            }),
        }
    }
}

/// Persisted row in `change_requests`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeRequestRecord {
    pub req_id: ChangeReqId,
    pub session_id: Option<SessionId>,
    pub bot_id: Option<BotId>,
    pub target_package_id: String,
    pub rationale: String,
    pub diff_text: String,
    pub permission_delta: serde_json::Value,
    pub status: ChangeRequestStatus,
    pub reviewer_note: Option<String>,
    pub created_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

/// Async CRUD repository for plugin KV state, package snapshots, and change requests.
#[derive(Debug, Clone)]
pub struct PackagesRepo {
    db: StorageDb,
}

/// One stored security review of a package's file tree (`package_reviews`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageReviewRecord {
    pub package_id: String,
    /// SHA-256 over the package file tree that was reviewed (`compute_dir_tree_hash`).
    pub content_sha256: String,
    /// `pass` or `fail`.
    pub verdict: String,
    pub model: String,
    /// The full review (summary and findings) as JSON.
    pub report_json: String,
    pub reviewed_at_ms: i64,
}

fn package_review_from_row(row: &Row<'_>) -> rusqlite::Result<PackageReviewRecord> {
    Ok(PackageReviewRecord {
        package_id: row.get(0)?,
        content_sha256: row.get(1)?,
        verdict: row.get(2)?,
        model: row.get(3)?,
        report_json: row.get(4)?,
        reviewed_at_ms: row.get(5)?,
    })
}

impl PackagesRepo {
    /// Stores the review of one package file tree. A new review of the same tree replaces the
    /// older one.
    pub async fn upsert_package_review(&self, record: &PackageReviewRecord) -> Result<()> {
        let r = record.clone();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO package_reviews (
                        package_id, content_sha256, verdict, model, report_json, reviewed_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(package_id, content_sha256) DO UPDATE SET
                        verdict = excluded.verdict,
                        model = excluded.model,
                        report_json = excluded.report_json,
                        reviewed_at_ms = excluded.reviewed_at_ms",
                    params![
                        r.package_id,
                        r.content_sha256,
                        r.verdict,
                        r.model,
                        r.report_json,
                        r.reviewed_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// The review of exactly this file tree of `package_id`, if there is one.
    pub async fn get_package_review(
        &self,
        package_id: &str,
        content_sha256: &str,
    ) -> Result<Option<PackageReviewRecord>> {
        let package_id = package_id.to_owned();
        let sha = content_sha256.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT package_id, content_sha256, verdict, model, report_json,
                                reviewed_at_ms
                         FROM package_reviews WHERE package_id = ?1 AND content_sha256 = ?2",
                        params![package_id, sha],
                        package_review_from_row,
                    )
                    .optional()?)
            })
            .await
    }

    /// Every stored review with a `pass` verdict (any package, any tree).
    pub async fn list_passed_package_reviews(&self) -> Result<Vec<PackageReviewRecord>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT package_id, content_sha256, verdict, model, report_json,
                            reviewed_at_ms
                     FROM package_reviews WHERE verdict = 'pass'",
                )?;
                let rows = stmt
                    .query_map([], package_review_from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts or updates a plugin key-value entry.
    pub async fn upsert_plugin_kv(&self, record: &PluginKvRecord) -> Result<()> {
        let plugin_id = record.plugin_id.clone();
        let key = record.key.clone();
        let value_json = serde_json::to_string(&record.value)?;
        let updated_at_ms = record.updated_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO plugin_kv (plugin_id, key, value_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(plugin_id, key) DO UPDATE SET
                        value_json = excluded.value_json,
                        updated_at_ms = excluded.updated_at_ms",
                    params![plugin_id, key, value_json, updated_at_ms],
                )?;
                Ok(())
            })
            .await
    }

    /// Inserts or updates a plugin key-value entry if the plugin stays within `quota`
    /// afterwards. The check and the write run in one transaction on the writer thread, so
    /// two concurrent writes cannot both pass it. Fails with [`StorageError::QuotaExceeded`].
    pub async fn upsert_plugin_kv_within(
        &self,
        record: &PluginKvRecord,
        quota: PluginKvQuota,
    ) -> Result<()> {
        let plugin_id = record.plugin_id.clone();
        let key = record.key.clone();
        let value_json = serde_json::to_string(&record.value)?;
        let updated_at_ms = record.updated_at_ms;
        quota.check_entry(&key, value_json.len())?;

        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let (others, other_bytes): (i64, i64) = tx.query_row(
                    "SELECT COUNT(*),
                            COALESCE(SUM(LENGTH(CAST(key AS BLOB))
                                       + LENGTH(CAST(value_json AS BLOB))), 0)
                     FROM plugin_kv
                     WHERE plugin_id = ?1 AND key <> ?2",
                    params![plugin_id, key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let keys = u64::try_from(others).unwrap_or(0).saturating_add(1);
                let bytes = u64::try_from(other_bytes)
                    .unwrap_or(0)
                    .saturating_add((key.len() + value_json.len()) as u64);
                quota.check_totals(keys, bytes)?;
                tx.execute(
                    "INSERT INTO plugin_kv (plugin_id, key, value_json, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(plugin_id, key) DO UPDATE SET
                        value_json = excluded.value_json,
                        updated_at_ms = excluded.updated_at_ms",
                    params![plugin_id, key, value_json, updated_at_ms],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Fetches a single plugin key-value entry.
    pub async fn get_plugin_kv(
        &self,
        plugin_id: &str,
        key: &str,
    ) -> Result<Option<PluginKvRecord>> {
        let pid = plugin_id.to_owned();
        let k = key.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT plugin_id, key, value_json, updated_at_ms
                         FROM plugin_kv
                         WHERE plugin_id = ?1 AND key = ?2",
                        params![pid, k],
                        RawPluginKvRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists all KV entries belonging to `plugin_id`.
    pub async fn list_plugin_kv(&self, plugin_id: &str) -> Result<Vec<PluginKvRecord>> {
        let pid = plugin_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT plugin_id, key, value_json, updated_at_ms
                     FROM plugin_kv
                     WHERE plugin_id = ?1
                     ORDER BY key ASC",
                )?;
                let rows = stmt.query_map(params![pid], RawPluginKvRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Replaces every KV entry of `plugin_id` with `records` in one transaction: readers see
    /// either the old set or the new one, never a mix. Records of other plugins are refused.
    pub async fn replace_plugin_kv(
        &self,
        plugin_id: &str,
        records: &[PluginKvRecord],
    ) -> Result<()> {
        let pid = plugin_id.to_owned();
        let mut rows = Vec::with_capacity(records.len());
        for record in records {
            if record.plugin_id != plugin_id {
                return Err(StorageError::InvalidArgument(format!(
                    "plugin_kv row of `{}` in a restore of `{plugin_id}`",
                    record.plugin_id
                )));
            }
            rows.push((
                record.key.clone(),
                serde_json::to_string(&record.value)?,
                record.updated_at_ms,
            ));
        }
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                tx.execute("DELETE FROM plugin_kv WHERE plugin_id = ?1", params![pid])?;
                for (key, value_json, updated_at_ms) in rows {
                    tx.execute(
                        "INSERT INTO plugin_kv (plugin_id, key, value_json, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![pid, key, value_json, updated_at_ms],
                    )?;
                }
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Deletes a plugin key-value entry, returning `true` if removed.
    pub async fn delete_plugin_kv(&self, plugin_id: &str, key: &str) -> Result<bool> {
        let pid = plugin_id.to_owned();
        let k = key.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM plugin_kv WHERE plugin_id = ?1 AND key = ?2",
                    params![pid, k],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Persists a package snapshot for deterministic rollback.
    pub async fn save_package_snapshot(&self, snapshot: &PackageSnapshotRecord) -> Result<()> {
        let snapshot_id = snapshot.snapshot_id.clone();
        let package_id = snapshot.package_id.clone();
        let archive_blob = snapshot.archive_blob.clone();
        let plugin_kv_json = serde_json::to_string(&snapshot.plugin_kv)?;
        let base_upstream_rev = snapshot.base_upstream_rev.clone();
        let created_at_ms = snapshot.created_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO package_snapshots (
                        snapshot_id, package_id, archive_blob, plugin_kv_json, base_upstream_rev, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(snapshot_id) DO UPDATE SET
                        package_id = excluded.package_id,
                        archive_blob = excluded.archive_blob,
                        plugin_kv_json = excluded.plugin_kv_json,
                        base_upstream_rev = excluded.base_upstream_rev,
                        created_at_ms = excluded.created_at_ms",
                    params![
                        snapshot_id,
                        package_id,
                        archive_blob,
                        plugin_kv_json,
                        base_upstream_rev,
                        created_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Returns the most recently created snapshot for `package_id`.
    pub async fn get_latest_snapshot(
        &self,
        package_id: &str,
    ) -> Result<Option<PackageSnapshotRecord>> {
        let pkg = package_id.to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT snapshot_id, package_id, archive_blob, plugin_kv_json, base_upstream_rev, created_at_ms
                         FROM package_snapshots
                         WHERE package_id = ?1
                         ORDER BY created_at_ms DESC, rowid DESC
                         LIMIT 1",
                        params![pkg],
                        RawSnapshotRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists all snapshots for `package_id` newest first.
    pub async fn list_snapshots(&self, package_id: &str) -> Result<Vec<PackageSnapshotRecord>> {
        let pkg = package_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT snapshot_id, package_id, archive_blob, plugin_kv_json, base_upstream_rev, created_at_ms
                     FROM package_snapshots
                     WHERE package_id = ?1
                     ORDER BY created_at_ms DESC, rowid DESC",
                )?;
                let rows = stmt.query_map(params![pkg], RawSnapshotRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Inserts a new `SEC-U1` self-update change request.
    pub async fn insert_change_request(&self, req: &ChangeRequestRecord) -> Result<()> {
        let req_id = req.req_id.as_str().to_owned();
        let session_id = req.session_id.as_ref().map(|s| s.as_str().to_owned());
        let bot_id = req.bot_id.as_ref().map(|b| b.as_str().to_owned());
        let target_package_id = req.target_package_id.clone();
        let rationale = req.rationale.clone();
        let diff_text = req.diff_text.clone();
        let permission_delta_json = serde_json::to_string(&req.permission_delta)?;
        let status = req.status.as_str().to_owned();
        let reviewer_note = req.reviewer_note.clone();
        let created_at_ms = req.created_at_ms;
        let resolved_at_ms = req.resolved_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO change_requests (
                        req_id, session_id, bot_id, target_package_id, rationale, diff_text,
                        permission_delta_json, status, reviewer_note, created_at_ms, resolved_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        req_id,
                        session_id,
                        bot_id,
                        target_package_id,
                        rationale,
                        diff_text,
                        permission_delta_json,
                        status,
                        reviewer_note,
                        created_at_ms,
                        resolved_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches a single change request by `ChangeReqId`.
    pub async fn get_change_request(
        &self,
        req_id: &ChangeReqId,
    ) -> Result<Option<ChangeRequestRecord>> {
        let id = req_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT req_id, session_id, bot_id, target_package_id, rationale, diff_text,
                                permission_delta_json, status, reviewer_note, created_at_ms, resolved_at_ms
                         FROM change_requests
                         WHERE req_id = ?1",
                        params![id],
                        RawChangeRequestRow::from_row,
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists change requests optionally filtered by `status`.
    pub async fn list_change_requests(
        &self,
        status: Option<ChangeRequestStatus>,
    ) -> Result<Vec<ChangeRequestRecord>> {
        let status_str = status.map(|s| s.as_str().to_owned());
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT req_id, session_id, bot_id, target_package_id, rationale, diff_text,
                            permission_delta_json, status, reviewer_note, created_at_ms, resolved_at_ms
                     FROM change_requests
                     WHERE (?1 IS NULL OR status = ?1)
                     ORDER BY created_at_ms DESC",
                )?;
                let rows = stmt.query_map(params![status_str], RawChangeRequestRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Moves a change request from status `from` to `to` in one conditional `UPDATE`.
    /// Returns `true` only when this call made the transition: a concurrent resolution
    /// that got there first leaves this one with `false` (review-3 S-M10).
    pub async fn transition_change_request_status(
        &self,
        req_id: &ChangeReqId,
        from: ChangeRequestStatus,
        to: ChangeRequestStatus,
        reviewer_note: Option<&str>,
        resolved_at_ms: Option<i64>,
    ) -> Result<bool> {
        let id = req_id.as_str().to_owned();
        let from_str = from.as_str().to_owned();
        let to_str = to.as_str().to_owned();
        let note = reviewer_note.map(ToOwned::to_owned);

        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE change_requests
                     SET status = ?3,
                         reviewer_note = COALESCE(?4, reviewer_note),
                         resolved_at_ms = COALESCE(?5, resolved_at_ms)
                     WHERE req_id = ?1 AND status = ?2",
                    params![id, from_str, to_str, note, resolved_at_ms],
                )?;
                Ok(changed == 1)
            })
            .await
    }

    /// Updates a change request's status, optional reviewer note, and resolution timestamp.
    pub async fn update_change_request_status(
        &self,
        req_id: &ChangeReqId,
        status: ChangeRequestStatus,
        reviewer_note: Option<&str>,
        resolved_at_ms: Option<i64>,
    ) -> Result<bool> {
        let id = req_id.as_str().to_owned();
        let status_str = status.as_str().to_owned();
        let note = reviewer_note.map(ToOwned::to_owned);

        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE change_requests
                     SET status = ?2,
                         reviewer_note = COALESCE(?3, reviewer_note),
                         resolved_at_ms = COALESCE(?4, resolved_at_ms)
                     WHERE req_id = ?1",
                    params![id, status_str, note, resolved_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }
}

struct RawPluginKvRow {
    plugin_id: String,
    key: String,
    value_json: String,
    updated_at_ms: i64,
}

impl RawPluginKvRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            plugin_id: row.get(0)?,
            key: row.get(1)?,
            value_json: row.get(2)?,
            updated_at_ms: row.get(3)?,
        })
    }

    fn into_record(self) -> Result<PluginKvRecord> {
        Ok(PluginKvRecord {
            plugin_id: self.plugin_id,
            key: self.key,
            value: serde_json::from_str(&self.value_json)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}

struct RawSnapshotRow {
    snapshot_id: String,
    package_id: String,
    archive_blob: Vec<u8>,
    plugin_kv_json: String,
    base_upstream_rev: Option<String>,
    created_at_ms: i64,
}

impl RawSnapshotRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            snapshot_id: row.get(0)?,
            package_id: row.get(1)?,
            archive_blob: row.get(2)?,
            plugin_kv_json: row.get(3)?,
            base_upstream_rev: row.get(4)?,
            created_at_ms: row.get(5)?,
        })
    }

    fn into_record(self) -> Result<PackageSnapshotRecord> {
        Ok(PackageSnapshotRecord {
            snapshot_id: self.snapshot_id,
            package_id: self.package_id,
            archive_blob: self.archive_blob,
            plugin_kv: serde_json::from_str(&self.plugin_kv_json)?,
            base_upstream_rev: self.base_upstream_rev,
            created_at_ms: self.created_at_ms,
        })
    }
}

struct RawChangeRequestRow {
    req_id: String,
    session_id: Option<String>,
    bot_id: Option<String>,
    target_package_id: String,
    rationale: String,
    diff_text: String,
    permission_delta_json: String,
    status: String,
    reviewer_note: Option<String>,
    created_at_ms: i64,
    resolved_at_ms: Option<i64>,
}

impl RawChangeRequestRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            req_id: row.get(0)?,
            session_id: row.get(1)?,
            bot_id: row.get(2)?,
            target_package_id: row.get(3)?,
            rationale: row.get(4)?,
            diff_text: row.get(5)?,
            permission_delta_json: row.get(6)?,
            status: row.get(7)?,
            reviewer_note: row.get(8)?,
            created_at_ms: row.get(9)?,
            resolved_at_ms: row.get(10)?,
        })
    }

    fn into_record(self) -> Result<ChangeRequestRecord> {
        Ok(ChangeRequestRecord {
            req_id: ChangeReqId::from_str(&self.req_id)?,
            session_id: self
                .session_id
                .as_deref()
                .map(SessionId::from_str)
                .transpose()?,
            bot_id: self.bot_id.as_deref().map(BotId::from_str).transpose()?,
            target_package_id: self.target_package_id,
            rationale: self.rationale,
            diff_text: self.diff_text,
            permission_delta: serde_json::from_str(&self.permission_delta_json)?,
            status: ChangeRequestStatus::from_str(&self.status)?,
            reviewer_note: self.reviewer_note,
            created_at_ms: self.created_at_ms,
            resolved_at_ms: self.resolved_at_ms,
        })
    }
}
