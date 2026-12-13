//! Repository for the `projects` table.

use crate::db::StorageDb;
use crate::error::Result;
use crate::repos::StoredTrustStatus;
use bs_proto::{ProjectId, ProjectManifest, ProjectSettings};
use rusqlite::{params, OptionalExtension, Row};
use std::str::FromStr;

/// Persisted row in the `projects` table.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRecord {
    pub project_id: ProjectId,
    pub name: String,
    pub anchor_path: String,
    pub repo_path: Option<String>,
    pub manifest: ProjectManifest,
    pub trust_status: StoredTrustStatus,
    pub updated_at_ms: i64,
}

/// Async CRUD repository for projects.
#[derive(Debug, Clone)]
pub struct ProjectsRepo {
    db: StorageDb,
}

impl ProjectsRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Inserts or updates a project record by `project_id`.
    pub async fn upsert_project(&self, record: &ProjectRecord) -> Result<()> {
        let project_id = record.project_id.as_str().to_owned();
        let name = record.name.clone();
        let anchor_path = record.anchor_path.clone();
        let repo_path = record.repo_path.clone();
        let manifest_json = serde_json::to_string(&record.manifest)?;
        let trust_status = record.trust_status.as_str().to_owned();
        let updated_at_ms = record.updated_at_ms;

        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO projects (
                        project_id, name, anchor_path, repo_path, manifest_json, trust_status, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(project_id) DO UPDATE SET
                        name = excluded.name,
                        anchor_path = excluded.anchor_path,
                        repo_path = excluded.repo_path,
                        manifest_json = excluded.manifest_json,
                        trust_status = excluded.trust_status,
                        updated_at_ms = excluded.updated_at_ms",
                    params![
                        project_id,
                        name,
                        anchor_path,
                        repo_path,
                        manifest_json,
                        trust_status,
                        updated_at_ms
                    ],
                )?;
                Ok(())
            })
            .await
    }

    /// Fetches a single project by its `ProjectId`.
    pub async fn get_project(&self, project_id: &ProjectId) -> Result<Option<ProjectRecord>> {
        let id = project_id.as_str().to_owned();
        self.db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT project_id, name, anchor_path, repo_path, manifest_json, trust_status, updated_at_ms
                         FROM projects
                         WHERE project_id = ?1",
                        params![id],
                        |r| Ok(RawProjectRow::from_row(r)),
                    )
                    .optional()?;
                match row {
                    Some(raw) => Ok(Some(raw?.into_record()?)),
                    None => Ok(None),
                }
            })
            .await
    }

    /// Lists all persisted projects ordered by `project_id`.
    pub async fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        self.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT project_id, name, anchor_path, repo_path, manifest_json, trust_status, updated_at_ms
                     FROM projects
                     ORDER BY project_id ASC",
                )?;
                let rows = stmt.query_map([], RawProjectRow::from_row)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?.into_record()?);
                }
                Ok(out)
            })
            .await
    }

    /// Updates only the `trust_status` and `updated_at_ms` of an existing project.
    pub async fn update_trust_status(
        &self,
        project_id: &ProjectId,
        trust_status: StoredTrustStatus,
        updated_at_ms: i64,
    ) -> Result<bool> {
        let id = project_id.as_str().to_owned();
        let status = trust_status.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "UPDATE projects SET trust_status = ?2, updated_at_ms = ?3 WHERE project_id = ?1",
                    params![id, status, updated_at_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Replaces the name, icon and Bots of a stored project (its `project.settings.toml`) and
    /// leaves its context and trust status as they are. Returns the updated record, or `None`
    /// when there is no such project. One write transaction, so a concurrent trust change is
    /// never overwritten.
    pub async fn update_settings(
        &self,
        project_id: &ProjectId,
        settings: &ProjectSettings,
        updated_at_ms: i64,
    ) -> Result<Option<ProjectRecord>> {
        let id = project_id.as_str().to_owned();
        let settings = settings.clone();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let row = tx
                    .query_row(
                        "SELECT project_id, name, anchor_path, repo_path, manifest_json, trust_status, updated_at_ms
                         FROM projects
                         WHERE project_id = ?1",
                        params![id],
                        |r| Ok(RawProjectRow::from_row(r)),
                    )
                    .optional()?;
                let Some(raw) = row else {
                    return Ok(None);
                };
                let mut record = raw?.into_record()?;
                record.name = settings.name.clone();
                record.manifest = record.manifest.with_settings(settings);
                record.updated_at_ms = updated_at_ms;
                tx.execute(
                    "UPDATE projects SET name = ?2, manifest_json = ?3, updated_at_ms = ?4
                     WHERE project_id = ?1",
                    params![
                        id,
                        record.name,
                        serde_json::to_string(&record.manifest)?,
                        updated_at_ms
                    ],
                )?;
                tx.commit()?;
                Ok(Some(record))
            })
            .await
    }

    /// Deletes a project by ID, returning `true` if a row was removed.
    pub async fn delete_project(&self, project_id: &ProjectId) -> Result<bool> {
        let id = project_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed =
                    conn.execute("DELETE FROM projects WHERE project_id = ?1", params![id])?;
                Ok(changed > 0)
            })
            .await
    }
}

struct RawProjectRow {
    project_id: String,
    name: String,
    anchor_path: String,
    repo_path: Option<String>,
    manifest_json: String,
    trust_status: String,
    updated_at_ms: i64,
}

impl RawProjectRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            project_id: row.get(0)?,
            name: row.get(1)?,
            anchor_path: row.get(2)?,
            repo_path: row.get(3)?,
            manifest_json: row.get(4)?,
            trust_status: row.get(5)?,
            updated_at_ms: row.get(6)?,
        })
    }

    fn into_record(self) -> Result<ProjectRecord> {
        Ok(ProjectRecord {
            project_id: ProjectId::from_str(&self.project_id)?,
            name: self.name,
            anchor_path: self.anchor_path,
            repo_path: self.repo_path,
            manifest: serde_json::from_str(&self.manifest_json)?,
            trust_status: StoredTrustStatus::from_str(&self.trust_status)?,
            updated_at_ms: self.updated_at_ms,
        })
    }
}
