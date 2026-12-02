//! File-change source for `fs.changed` environment triggers (`T4.2`).
//!
//! Watches the root folder of each trusted Project while some trusted Bot has an `fs.changed`
//! trigger. Changes under version-control, build and Bot Swarm folders are ignored, so a build
//! or a task worktree does not fire triggers. The environment engine batches the paths of a
//! burst over its quiet window and starts one automation per matching trigger.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bs_proto::ProjectId;
use bs_storage::{ProjectRecord, StorageDb, StoredTrustStatus};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, warn};

/// Folder names whose contents never fire `fs.changed`.
const IGNORED_DIRS: [&str; 5] = [".git", "target", "node_modules", ".bot-swarm", ".DS_Store"];

/// Whether a change at `path` (inside a watched root) is worth a trigger.
pub fn is_relevant_change(path: &Path) -> bool {
    !path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|name| IGNORED_DIRS.contains(&name))
    })
}

/// The folder a Project's files live in: its repository, else the folder that holds
/// `.bot-swarm/`.
pub fn project_root(project: &ProjectRecord) -> Option<PathBuf> {
    if let Some(repo) = project.repo_path.as_ref().map(PathBuf::from) {
        return Some(repo);
    }
    let anchor = PathBuf::from(&project.anchor_path);
    if anchor.file_name().is_some_and(|n| n == ".bot-swarm") {
        return anchor.parent().map(Path::to_path_buf);
    }
    None
}

/// Watches Project roots and sends `(project, changed path)` for relevant changes.
pub struct ProjectFsWatcher {
    tx: UnboundedSender<(ProjectId, PathBuf)>,
    state: Mutex<WatchState>,
}

#[derive(Default)]
struct WatchState {
    watcher: Option<RecommendedWatcher>,
    /// Canonical root → Project.
    roots: BTreeMap<PathBuf, ProjectId>,
}

impl ProjectFsWatcher {
    pub fn new(tx: UnboundedSender<(ProjectId, PathBuf)>) -> Self {
        Self {
            tx,
            state: Mutex::new(WatchState::default()),
        }
    }

    /// The roots watched now.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .roots
            .keys()
            .cloned()
            .collect()
    }

    /// Watches the roots of every trusted Project when `active`, and nothing otherwise.
    pub async fn refresh(&self, db: &StorageDb, active: bool) {
        let mut wanted: BTreeMap<PathBuf, ProjectId> = BTreeMap::new();
        if active {
            match db.projects().list_projects().await {
                Ok(projects) => {
                    for project in projects {
                        if project.trust_status != StoredTrustStatus::Trusted {
                            continue;
                        }
                        let Some(root) = project_root(&project).filter(|r| r.is_dir()) else {
                            continue;
                        };
                        let root = std::fs::canonicalize(&root).unwrap_or(root);
                        wanted.insert(root, project.project_id);
                    }
                }
                Err(err) => warn!(error = %err, "could not list Projects for file watching"),
            }
        }

        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if wanted == state.roots {
            return;
        }
        // Rebuild the watcher with the wanted roots (the set changes rarely).
        state.watcher = None;
        state.roots.clear();
        if wanted.is_empty() {
            return;
        }
        let tx = self.tx.clone();
        let routes: Vec<(PathBuf, ProjectId)> =
            wanted.iter().map(|(r, p)| (r.clone(), p.clone())).collect();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if !matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            ) {
                return;
            }
            for path in event.paths {
                // The longest matching root owns the path (nested Projects).
                let owner = routes
                    .iter()
                    .filter(|(root, _)| path.starts_with(root))
                    .max_by_key(|(root, _)| root.as_os_str().len());
                let Some((root, project)) = owner else {
                    continue;
                };
                let relative = path.strip_prefix(root).unwrap_or(&path);
                if is_relevant_change(relative) {
                    let _ = tx.send((project.clone(), path.clone()));
                }
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(err) => {
                warn!(error = %err, "could not start the Project file watcher");
                return;
            }
        };
        for (root, project) in &wanted {
            match watcher.watch(root, RecursiveMode::Recursive) {
                Ok(()) => {
                    debug!(root = %root.display(), %project, "watching Project files");
                    state.roots.insert(root.clone(), project.clone());
                }
                Err(err) => {
                    warn!(root = %root.display(), error = %err, "could not watch a Project")
                }
            }
        }
        state.watcher = Some(watcher);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_and_tool_folders_are_ignored() {
        assert!(is_relevant_change(Path::new("src/main.rs")));
        assert!(!is_relevant_change(Path::new(".git/index")));
        assert!(!is_relevant_change(Path::new("target/debug/app")));
        assert!(!is_relevant_change(Path::new(
            "web/node_modules/x/index.js"
        )));
        assert!(!is_relevant_change(Path::new(
            ".bot-swarm/worktrees/s1/a.rs"
        )));
    }
}
