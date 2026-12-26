//! Repository for the `recent_files` table (per-Project and global recent files).

use crate::db::StorageDb;
use crate::error::Result;
use bs_proto::ProjectId;
use rusqlite::{params, Row};
use std::str::FromStr;

/// Maximum recent file rows kept per Project.
pub const MAX_RECENT_PER_PROJECT: usize = 50;

/// One row of the `recent_files` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentFileRecord {
    pub project_id: ProjectId,
    pub mount_id: String,
    pub uri: String,
    pub name: String,
    pub display_path: String,
    pub insert_path: String,
    pub mount_kind: String,
    pub opened_at_ms: i64,
}

/// Async CRUD repository for recently opened or referenced project files.
#[derive(Debug, Clone)]
pub struct RecentFilesRepo {
    db: StorageDb,
}

impl RecentFilesRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Upserts a recent file entry and prunes older rows for the same Project past
    /// [`MAX_RECENT_PER_PROJECT`].
    pub async fn record(&self, entry: &RecentFileRecord) -> Result<()> {
        let project_id = entry.project_id.as_str().to_owned();
        let mount_id = entry.mount_id.clone();
        let uri = entry.uri.clone();
        let name = entry.name.clone();
        let display_path = entry.display_path.clone();
        let insert_path = entry.insert_path.clone();
        let mount_kind = entry.mount_kind.clone();
        let opened_at_ms = entry.opened_at_ms;
        let max_keep = MAX_RECENT_PER_PROJECT as i64;

        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO recent_files (
                        project_id, mount_id, uri, name, display_path, insert_path, mount_kind, opened_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(project_id, mount_id, uri) DO UPDATE SET
                        name = excluded.name,
                        display_path = excluded.display_path,
                        insert_path = excluded.insert_path,
                        mount_kind = excluded.mount_kind,
                        opened_at_ms = excluded.opened_at_ms",
                    params![
                        project_id,
                        mount_id,
                        uri,
                        name,
                        display_path,
                        insert_path,
                        mount_kind,
                        opened_at_ms,
                    ],
                )?;
                tx.execute(
                    "DELETE FROM recent_files
                     WHERE project_id = ?1
                       AND rowid NOT IN (
                           SELECT rowid FROM recent_files
                           WHERE project_id = ?1
                           ORDER BY opened_at_ms DESC, rowid DESC
                           LIMIT ?2
                       )",
                    params![project_id, max_keep],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
    }

    /// Lists recent files newest first: scoped to `project_id` when `Some`, or across all
    /// Projects when `None`.
    pub async fn list(
        &self,
        project_id: Option<&ProjectId>,
        limit: usize,
    ) -> Result<Vec<RecentFileRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let pid = project_id.map(|p| p.as_str().to_owned());
        let cap = limit.min(200) as i64;
        self.db
            .read(move |conn| {
                let mut out = Vec::new();
                match pid {
                    Some(pid) => {
                        let mut stmt = conn.prepare(
                            "SELECT project_id, mount_id, uri, name, display_path, insert_path, mount_kind, opened_at_ms
                             FROM recent_files
                             WHERE project_id = ?1
                             ORDER BY opened_at_ms DESC, rowid DESC
                             LIMIT ?2",
                        )?;
                        let rows = stmt.query_map(params![pid, cap], RawRecentFileRow::from_row)?;
                        for row in rows {
                            out.push(row?.into_record()?);
                        }
                    }
                    None => {
                        let mut stmt = conn.prepare(
                            "SELECT project_id, mount_id, uri, name, display_path, insert_path, mount_kind, opened_at_ms
                             FROM recent_files
                             ORDER BY opened_at_ms DESC, rowid DESC
                             LIMIT ?1",
                        )?;
                        let rows = stmt.query_map(params![cap], RawRecentFileRow::from_row)?;
                        for row in rows {
                            out.push(row?.into_record()?);
                        }
                    }
                }
                Ok(out)
            })
            .await
    }

    /// Removes one entry (for example when a file no longer exists).
    pub async fn remove(&self, project_id: &ProjectId, mount_id: &str, uri: &str) -> Result<bool> {
        let pid = project_id.as_str().to_owned();
        let mid = mount_id.to_owned();
        let u = uri.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM recent_files WHERE project_id = ?1 AND mount_id = ?2 AND uri = ?3",
                    params![pid, mid, u],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Removes all recent file entries belonging to `project_id`.
    pub async fn delete_for_project(&self, project_id: &ProjectId) -> Result<usize> {
        let pid = project_id.as_str().to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM recent_files WHERE project_id = ?1",
                    params![pid],
                )?;
                Ok(changed)
            })
            .await
    }
}

struct RawRecentFileRow {
    project_id: String,
    mount_id: String,
    uri: String,
    name: String,
    display_path: String,
    insert_path: String,
    mount_kind: String,
    opened_at_ms: i64,
}

impl RawRecentFileRow {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            project_id: row.get(0)?,
            mount_id: row.get(1)?,
            uri: row.get(2)?,
            name: row.get(3)?,
            display_path: row.get(4)?,
            insert_path: row.get(5)?,
            mount_kind: row.get(6)?,
            opened_at_ms: row.get(7)?,
        })
    }

    fn into_record(self) -> Result<RecentFileRecord> {
        Ok(RecentFileRecord {
            project_id: ProjectId::from_str(&self.project_id)?,
            mount_id: self.mount_id,
            uri: self.uri,
            name: self.name,
            display_path: self.display_path,
            insert_path: self.insert_path,
            mount_kind: self.mount_kind,
            opened_at_ms: self.opened_at_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    fn sample(project: &str, name: &str, opened_at_ms: i64) -> RecentFileRecord {
        RecentFileRecord {
            project_id: ProjectId::new(project),
            mount_id: "local_dir".to_owned(),
            uri: format!("local://local_dir/docs/{name}"),
            name: name.to_owned(),
            display_path: format!("docs/{name}"),
            insert_path: format!("/repo/docs/{name}"),
            mount_kind: "local_dir".to_owned(),
            opened_at_ms,
        }
    }

    #[tokio::test]
    async fn recent_files_lists_per_project_and_globally_and_updates_timestamp() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let repo = db.recent_files();

        repo.record(&sample("proj_a", "spec.md", 10)).await?;
        repo.record(&sample("proj_b", "plan.md", 20)).await?;
        repo.record(&sample("proj_a", "readme.md", 30)).await?;
        // Re-opening spec.md moves it to the top.
        repo.record(&sample("proj_a", "spec.md", 40)).await?;

        let global = repo.list(None, 10).await?;
        let names: Vec<&str> = global.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["spec.md", "readme.md", "plan.md"]);

        let proj_a = repo.list(Some(&ProjectId::new("proj_a")), 10).await?;
        let a_names: Vec<&str> = proj_a.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(a_names, vec!["spec.md", "readme.md"]);

        assert!(
            repo.remove(
                &ProjectId::new("proj_a"),
                "local_dir",
                "local://local_dir/docs/spec.md"
            )
            .await?
        );
        let after = repo.list(Some(&ProjectId::new("proj_a")), 10).await?;
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].name, "readme.md");
        Ok(())
    }
}
