//! Self-update requests on disk.
//!
//! One folder for each request, in `<Bot Swarm home>/self-dev/requests/<request id>/`:
//!
//! ```text
//! request.json   the record ([`UpdateRequest`])
//! diff.patch     the full diff against the running build
//! build.log      the output of the sandboxed build
//! ```
//!
//! Files, not database tables: a database migration would stop an older build from opening the
//! data, and the older build is what a failed self-update rolls back to.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::classify::Flag;

/// Prefix of every request identifier.
pub const REQUEST_ID_PREFIX: &str = "sup_";

/// File name of the record in a request folder.
const RECORD_FILE: &str = "request.json";
/// File name of the full diff in a request folder.
pub const DIFF_FILE: &str = "diff.patch";
/// File name of the build output in a request folder.
pub const LOG_FILE: &str = "build.log";

/// Where a self-update request is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    /// Core builds the commit in its sandbox.
    Building,
    /// The build failed. The Bot can fix the commit and ask again.
    BuildFailed,
    /// The build passed and the user must decide.
    PendingApproval,
    /// The user rejected the update.
    Rejected,
    /// A newer request replaced this one before the user decided.
    Superseded,
    /// The user approved; Core installs the build.
    Installing,
    /// The build is installed and the app restarts into it.
    Installed,
    /// The new build started and reported that it is healthy.
    Active,
    /// The install failed. Nothing was changed.
    Failed,
    /// The new build did not start, and the previous build runs again.
    RolledBack,
}

impl UpdateStatus {
    /// Whether the request can still change without a new request.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            Self::Building | Self::PendingApproval | Self::Installing | Self::Installed
        )
    }
}

/// One commit, as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitLine {
    /// Short hash.
    pub sha: String,
    /// First line of the commit message.
    pub subject: String,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    /// Path in the repository.
    pub path: String,
    /// Git status letter (`A`, `M`, `D`, `R`, ...).
    pub status: String,
    /// Added lines (`None` for a binary file).
    pub additions: Option<u64>,
    /// Deleted lines (`None` for a binary file).
    pub deletions: Option<u64>,
}

/// A request of a Bot to build and install a commit of Bot Swarm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRequest {
    /// Identifier (`sup_<ulid>`).
    pub id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub status: UpdateStatus,
    /// What the Bot says the change does. Shown to the user as the Bot's words.
    pub summary: String,
    /// Session that asked, and the session that started it, if any.
    pub session_id: Option<String>,
    pub origin_session_id: Option<String>,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    /// The user's checkout of the Bot Swarm repository.
    pub repo_root: PathBuf,
    /// Task branch that holds the commit.
    pub branch: Option<String>,
    /// Full hash of the commit to build. Core resolved it; the Bot cannot name another one.
    pub commit: String,
    /// Build that ran when the request was made, and its commit. The diff is against it.
    pub base_build_id: Option<String>,
    pub base_commit: Option<String>,
    /// Build ID of the new build.
    pub build_id: Option<String>,
    /// Commits that the update adds to the running build.
    #[serde(default)]
    pub commits: Vec<CommitLine>,
    /// Commits of the running build that the update does not contain.
    #[serde(default)]
    pub reverts: Vec<CommitLine>,
    #[serde(default)]
    pub files: Vec<FileChange>,
    /// Sensitive areas that the diff touches. Any flag makes the approval need Touch ID.
    #[serde(default)]
    pub flags: Vec<Flag>,
    /// Things the user should know before the decision (not a sensitive area).
    #[serde(default)]
    pub warnings: Vec<String>,
    /// How long the build took.
    pub build_seconds: Option<u64>,
    /// Why the request failed, or what happened after the install.
    pub message: Option<String>,
}

impl UpdateRequest {
    /// Whether `session` made this request, or started the task that made it.
    pub fn belongs_to(&self, session: &bs_proto::SessionId) -> bool {
        let session = Some(session.as_str());
        self.session_id.as_deref() == session || self.origin_session_id.as_deref() == session
    }
}

/// Whether `id` has the form of a request identifier. Identifiers come from Bots and from the
/// approval window, and they name a folder: nothing else may pass.
pub fn is_request_id(id: &str) -> bool {
    id.strip_prefix(REQUEST_ID_PREFIX).is_some_and(|rest| {
        rest.len() == 26
            && rest
                .bytes()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    })
}

/// A new request identifier.
pub fn new_request_id() -> String {
    format!(
        "{REQUEST_ID_PREFIX}{}",
        ulid::Ulid::new().to_string().to_lowercase()
    )
}

/// The request folders of one Bot Swarm home.
#[derive(Debug)]
pub struct RequestStore {
    root: PathBuf,
    /// Serializes read-modify-write of a record.
    write_lock: Mutex<()>,
}

impl RequestStore {
    /// A store in `root` (`<Bot Swarm home>/self-dev/requests`).
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            write_lock: Mutex::new(()),
        }
    }

    fn dir(&self, id: &str) -> Option<PathBuf> {
        is_request_id(id).then(|| self.root.join(id))
    }

    /// Writes `request` (create or replace).
    pub fn save(&self, request: &UpdateRequest) -> std::io::Result<()> {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.save_locked(request)
    }

    fn save_locked(&self, request: &UpdateRequest) -> std::io::Result<()> {
        let dir = self
            .dir(&request.id)
            .ok_or_else(|| std::io::Error::other("invalid self-update request id"))?;
        std::fs::create_dir_all(&dir)?;
        let json = serde_json::to_vec_pretty(request).map_err(std::io::Error::other)?;
        write_atomic(&dir.join(RECORD_FILE), &json)
    }

    /// The request `id`, if it exists.
    pub fn load(&self, id: &str) -> Option<UpdateRequest> {
        let dir = self.dir(id)?;
        let bytes = std::fs::read(dir.join(RECORD_FILE)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Changes the request `id` with `change` and writes it. Returns the changed record, or
    /// `None` when the request does not exist or `change` refuses (returns `false`).
    pub fn update(
        &self,
        id: &str,
        change: impl FnOnce(&mut UpdateRequest) -> bool,
    ) -> std::io::Result<Option<UpdateRequest>> {
        let _guard = self.write_lock.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mut request) = self.load(id) else {
            return Ok(None);
        };
        if !change(&mut request) {
            return Ok(None);
        }
        request.updated_at_ms = chrono::Utc::now().timestamp_millis();
        self.save_locked(&request)?;
        Ok(Some(request))
    }

    /// Every request, oldest first.
    pub fn list(&self) -> Vec<UpdateRequest> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| is_request_id(name))
            .collect();
        // A ULID sorts by its creation time.
        ids.sort();
        ids.iter().filter_map(|id| self.load(id)).collect()
    }

    /// Path of file `name` of request `id`.
    pub fn file(&self, id: &str, name: &str) -> Option<PathBuf> {
        Some(self.dir(id)?.join(name))
    }

    /// Writes text file `name` of request `id`.
    pub fn write_text(&self, id: &str, name: &str, text: &str) -> std::io::Result<()> {
        let path = self
            .file(id, name)
            .ok_or_else(|| std::io::Error::other("invalid self-update request id"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        write_atomic(&path, text.as_bytes())
    }

    /// Text file `name` of request `id` ("" when it does not exist).
    pub fn read_text(&self, id: &str, name: &str) -> String {
        self.file(id, name)
            .and_then(|path| std::fs::read(path).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    }
}

/// Writes `bytes` to `path` through a temporary file and a rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// The last `max_chars` characters of `text`, from the start of a line when possible.
pub fn tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let cut: String = text.chars().skip(count - max_chars).collect();
    match cut.split_once('\n') {
        Some((_, rest)) if !rest.is_empty() => format!("[...]\n{rest}"),
        _ => format!("[...]{cut}"),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    pub(crate) fn sample(id: &str) -> UpdateRequest {
        UpdateRequest {
            id: id.to_owned(),
            created_at_ms: 1,
            updated_at_ms: 1,
            status: UpdateStatus::Building,
            summary: "Add a thing".to_owned(),
            session_id: Some("sess_1".to_owned()),
            origin_session_id: None,
            bot_id: Some("bot_main".to_owned()),
            project_id: None,
            repo_root: PathBuf::from("/repo"),
            branch: Some("bs/main/thing".to_owned()),
            commit: "a".repeat(40),
            base_build_id: None,
            base_commit: None,
            build_id: None,
            commits: Vec::new(),
            reverts: Vec::new(),
            files: Vec::new(),
            flags: Vec::new(),
            warnings: Vec::new(),
            build_seconds: None,
            message: None,
        }
    }

    #[test]
    fn a_request_id_cannot_name_another_folder() {
        assert!(is_request_id(&new_request_id()));
        for bad in [
            "",
            "sup_",
            "../../etc",
            "sup_../../../../../../../../etc",
            "sup_01HZZZZZZZZZZZZZZZZZZZZZZZ",
            "sup_01hzzzzzzzzzzzzzzzzzzzzzz/",
        ] {
            assert!(!is_request_id(bad), "{bad}");
        }
        let tmp = TempDir::new().expect("temp dir");
        let store = RequestStore::new(tmp.path().join("requests"));
        assert!(store.load("../outside").is_none());
        assert!(store.file("../outside", LOG_FILE).is_none());
        assert!(store.write_text("../outside", LOG_FILE, "x").is_err());
    }

    #[test]
    fn requests_are_saved_listed_in_order_and_updated() {
        let tmp = TempDir::new().expect("temp dir");
        let store = RequestStore::new(tmp.path().join("requests"));
        let first = sample("sup_00000000000000000000000001");
        let second = sample("sup_00000000000000000000000002");
        store.save(&second).expect("save");
        store.save(&first).expect("save");
        let ids: Vec<String> = store.list().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![first.id.clone(), second.id.clone()]);

        let changed = store
            .update(&first.id, |r| {
                r.status = UpdateStatus::PendingApproval;
                true
            })
            .expect("update")
            .expect("changed");
        assert_eq!(changed.status, UpdateStatus::PendingApproval);
        assert_eq!(
            store.load(&first.id).expect("load").status,
            UpdateStatus::PendingApproval
        );
        // A refused change writes nothing.
        let refused = store
            .update(&first.id, |r| {
                r.status = UpdateStatus::Rejected;
                false
            })
            .expect("update");
        assert!(refused.is_none());
        assert_eq!(
            store.load(&first.id).expect("load").status,
            UpdateStatus::PendingApproval
        );

        store.write_text(&first.id, LOG_FILE, "line").expect("log");
        assert_eq!(store.read_text(&first.id, LOG_FILE), "line");
        assert_eq!(store.read_text(&first.id, DIFF_FILE), "");
    }

    #[test]
    fn tail_keeps_the_end_from_a_line_start() {
        assert_eq!(tail("short", 100), "short");
        assert_eq!(tail("one\ntwo\nthree", 9), "[...]\nthree");
    }
}
