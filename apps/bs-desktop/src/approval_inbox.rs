//! Everything the approval window lists, counted for the tray, and when the window opens by
//! itself (review-3 U9).
//!
//! The window lists five kinds of items: self-updates, package change requests, configs that
//! wait for trust, paused workflow steps and upstream pull requests. A background task reads them every 1.5
//! seconds. It keeps the tray's *Approvals* count current and opens the window when an item
//! appears that was not there on the last look: also at startup, and for a `bot.toml` or
//! `project.toml` that an edit outside Bot Swarm made untrusted.

use std::collections::HashSet;
use std::time::Duration;

use tauri::{AppHandle, Manager};

use crate::error::Result;
use crate::ipc_commands::{approval_list_pending_impl, config_trust_list_pending_impl};
use crate::state::DesktopHostState;
use crate::trusted_ui::approval_window::open_or_focus_approval_window;
use crate::trusted_ui::TRUSTED_WINDOW_APPROVAL;
use crate::upstream_pr_commands::upstream_prs_pending_impl;
use crate::workflow_approval_commands::workflow_approvals_list_impl;

const POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// One key per item the approval window shows now. A key changes when the item changes in a
/// way that needs a new review (a config's key holds its content hash).
pub async fn pending_approval_keys(state: &DesktopHostState) -> Result<Vec<String>> {
    // Core reads the same lists the trusted window reads, so the count matches what it shows.
    let label = TRUSTED_WINDOW_APPROVAL;
    let mut keys = Vec::new();
    for item in approval_list_pending_impl(state, label).await? {
        keys.push(format!("package:{}", item.req_id));
    }
    for item in config_trust_list_pending_impl(state, label).await? {
        keys.push(format!("config:{}:{}", item.config_path, item.sha256));
    }
    for item in workflow_approvals_list_impl(state, label).await? {
        keys.push(format!("workflow:{}/{}", item.run_id, item.step_id));
    }
    for item in upstream_prs_pending_impl(state, label)? {
        keys.push(format!("upstream-pr:{}", item.request_id));
    }
    for id in crate::self_update_commands::self_update_pending_ids(state) {
        keys.push(format!("self-update:{id}"));
    }
    Ok(keys)
}

/// Decides when the approval window opens by itself.
///
/// It opens on the first look when anything waits (requests left from the last run), and later
/// when an item appears that was not there on the previous look. The same items on the next
/// look, or fewer items after the user answered some, do not take the focus again.
#[derive(Debug, Default)]
pub struct ApprovalInboxWatcher {
    seen: Option<HashSet<String>>,
}

impl ApprovalInboxWatcher {
    /// Takes the keys of the waiting items. Returns `true` when the window must open.
    pub fn observe(&mut self, keys: &[String]) -> bool {
        let current: HashSet<String> = keys.iter().cloned().collect();
        let open = match &self.seen {
            None => !current.is_empty(),
            Some(seen) => current.iter().any(|key| !seen.contains(key)),
        };
        self.seen = Some(current);
        open
    }
}

/// Starts the task that counts waiting approvals for the tray and opens the approval window.
pub fn spawn_approval_inbox_watcher(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut watcher = ApprovalInboxWatcher::default();
        loop {
            let keys = {
                let state = app.state::<DesktopHostState>();
                pending_approval_keys(state.inner()).await
            };
            match keys {
                Ok(keys) => {
                    if crate::tray::set_pending_approvals(keys.len()) {
                        let handle = app.clone();
                        if let Err(err) =
                            app.run_on_main_thread(move || crate::tray::refresh_tray(&handle))
                        {
                            tracing::warn!(error = %err, "failed to schedule tray refresh");
                        }
                    }
                    if watcher.observe(&keys) {
                        if let Err(err) = open_or_focus_approval_window(&app) {
                            tracing::warn!(error = %err, "could not open the approval window");
                        }
                    }
                }
                Err(err) => tracing::warn!(error = %err, "could not read waiting approvals"),
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn opens_at_startup_only_when_something_waits() {
        let mut empty = ApprovalInboxWatcher::default();
        assert!(!empty.observe(&[]));
        assert!(!empty.observe(&[]));

        let mut waiting = ApprovalInboxWatcher::default();
        assert!(waiting.observe(&keys(&["package:a"])));
        assert!(!waiting.observe(&keys(&["package:a"])));
    }

    #[test]
    fn opens_for_new_items_and_changed_configs_only() {
        let mut watcher = ApprovalInboxWatcher::default();
        assert!(!watcher.observe(&[]));
        // An external edit makes a bot.toml untrusted.
        assert!(watcher.observe(&keys(&["config:/b/bot.toml:111"])));
        assert!(!watcher.observe(&keys(&["config:/b/bot.toml:111"])));
        // The user answers one item: fewer items do not take the focus.
        assert!(watcher.observe(&keys(&["config:/b/bot.toml:111", "workflow:r/s"])));
        assert!(!watcher.observe(&keys(&["workflow:r/s"])));
        // The same file is edited again: a new hash is a new review.
        assert!(watcher.observe(&keys(&["workflow:r/s", "config:/b/bot.toml:222"])));
    }
}
