//! Clean-up of the files attached to chat messages (`<home>/attachments/<session_id>/`).
//!
//! A file is kept while a stored `user` event or a queued chat turn of its session names its
//! id. When retention deletes the event, or the session is deleted, the next maintenance pass
//! deletes the file, and the session's folder when it is empty. Files and folders younger than
//! a grace period are never deleted: the host writes a file just before it stores the event
//! that names it.

use crate::db::StorageDb;
use crate::error::Result;
use crate::workspace_layout::is_plain_session_id;
use rusqlite::params;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How old an unreferenced attachment file must be before a sweep deletes it.
pub const ATTACHMENT_SWEEP_GRACE: Duration = Duration::from_secs(60 * 60);

/// What one [`StorageDb::sweep_chat_attachments`] pass deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentSweepReport {
    pub files_deleted: usize,
    pub dirs_deleted: usize,
}

const REFERENCED_IDS_SQL: &str = "
    SELECT json_extract(j.value, '$.id') FROM session_events e,
        json_each(e.payload_json, '$.attachments') j
    WHERE e.session_id = ?1 AND e.role = 'user' AND json_valid(e.payload_json)
    UNION
    SELECT json_extract(j.value, '$.id') FROM pending_chat_turns p,
        json_each(p.origin_json, '$.attachments') j
    WHERE p.session_id = ?1 AND json_valid(p.origin_json)";

fn older_than(path: &Path, grace: Duration) -> bool {
    fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= grace)
}

fn session_dirs(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            let is_dir = entry.file_type().ok()?.is_dir();
            (is_dir && is_plain_session_id(&name)).then(|| (name, entry.path()))
        })
        .collect()
}

/// Deletes the entries of `dir` that `referenced` does not name and that are older than
/// `grace`, then `dir` itself when it is empty and older than `grace`.
fn sweep_dir(
    dir: &Path,
    referenced: &HashSet<String>,
    grace: Duration,
    report: &mut AttachmentSweepReport,
) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let id = name.split('.').next().unwrap_or_default();
            if referenced.contains(id) || !older_than(&path, grace) {
                continue;
            }
            // Only plain files and links are made here; a folder inside is left alone.
            let removable = entry.file_type().is_ok_and(|t| !t.is_dir());
            if removable && fs::remove_file(&path).is_ok() {
                report.files_deleted += 1;
            }
        }
    }
    let empty = fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
    if empty && older_than(dir, grace) && fs::remove_dir(dir).is_ok() {
        report.dirs_deleted += 1;
    }
}

impl StorageDb {
    /// Deletes attachment files under `attachments_root` (`<home>/attachments`) that no stored
    /// `user` event or queued chat turn of their session names, and empty session folders.
    /// Entries younger than `grace` stay.
    pub async fn sweep_chat_attachments(
        &self,
        attachments_root: &Path,
        grace: Duration,
    ) -> Result<AttachmentSweepReport> {
        let root = attachments_root.to_path_buf();
        let dirs = tokio::task::spawn_blocking(move || session_dirs(&root)).await?;
        let mut report = AttachmentSweepReport::default();
        for (session_id, dir) in dirs {
            let referenced: HashSet<String> = self
                .read(move |conn| {
                    let mut stmt = conn.prepare(REFERENCED_IDS_SQL)?;
                    let ids = stmt
                        .query_map(params![session_id], |row| row.get::<_, Option<String>>(0))?
                        .filter_map(|row| row.ok().flatten())
                        .collect();
                    Ok(ids)
                })
                .await?;
            report = tokio::task::spawn_blocking(move || {
                let mut report = report;
                sweep_dir(&dir, &referenced, grace, &mut report);
                report
            })
            .await?;
        }
        Ok(report)
    }
}
