//! The approvals that wait for the user, and the context each one belongs to.
//!
//! Six kinds of items wait for a decision: self-updates, package change requests, configs that
//! wait for trust, paused workflow steps, upstream pull requests and access requests. Each one
//! belongs to one context (see `docs/ux-rules.md`):
//!
//! - an item of a Bot belongs to the chat of that Bot;
//! - an item of a Project with no Bot belongs to every chat of that Project;
//! - an item with neither belongs to the Packages view.
//!
//! Nothing opens by itself. A background task reads the items every 1.5 seconds and gives them
//! to the approval panel ([`crate::approval_panel`]), which shows an item only in a slot of its
//! own context. The tray and the skin get counts, so they can show that something waits.

use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::access_commands::access_requests_pending_impl;
use crate::error::Result;
use crate::ipc_commands::{approval_list_pending_impl, config_trust_list_pending_impl};
use crate::state::DesktopHostState;
use crate::trusted_ui::TRUSTED_WINDOW_APPROVAL;
use crate::upstream_pr_commands::upstream_prs_pending_impl;
use crate::workflow_approval_commands::workflow_approvals_list_impl;

const POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// One item that waits for the user's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingApproval {
    /// Identifies the item in the approval panel. A key changes when the item changes in a way
    /// that needs a new review (the key of a config holds its content hash).
    #[serde(skip)]
    pub key: String,
    /// `self_update`, `package`, `config`, `workflow`, `upstream_pr` or `access`.
    pub kind: &'static str,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
}

/// What the user looks at where a skin reserved an approval slot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotSubject {
    /// The Bot of the open chat.
    #[serde(default)]
    pub bot_id: Option<String>,
    /// The Project of the open chat.
    #[serde(default)]
    pub project_id: Option<String>,
    /// `true` for the Packages view.
    #[serde(default)]
    pub packages: bool,
}

impl PendingApproval {
    fn new(
        key: String,
        kind: &'static str,
        bot_id: Option<String>,
        project_id: Option<String>,
    ) -> Self {
        Self {
            key,
            kind,
            bot_id,
            project_id,
        }
    }

    /// Whether a slot with `subject` shows this item.
    pub fn belongs_to(&self, subject: &SlotSubject) -> bool {
        match (&self.bot_id, &self.project_id) {
            (Some(bot), project) => {
                subject.bot_id.as_ref() == Some(bot)
                    && (project.is_none()
                        || subject.project_id.is_none()
                        || subject.project_id == *project)
            }
            (None, Some(project)) => subject.project_id.as_ref() == Some(project),
            (None, None) => subject.packages,
        }
    }
}

/// Drops the Bot or Project of an item when it is not a known one, so the item moves to a
/// context that exists (the Project, then the Packages view) and never waits where the user
/// cannot go.
pub fn keep_known_owners(
    items: &mut [PendingApproval],
    bots: &HashSet<String>,
    projects: &HashSet<String>,
) {
    for item in items {
        if item.bot_id.as_ref().is_some_and(|id| !bots.contains(id)) {
            item.bot_id = None;
        }
        if item
            .project_id
            .as_ref()
            .is_some_and(|id| !projects.contains(id))
        {
            item.project_id = None;
        }
    }
}

/// Every item that waits now, with its owner as stored (see [`keep_known_owners`]).
pub async fn pending_approvals(state: &DesktopHostState) -> Result<Vec<PendingApproval>> {
    // Core reads the same lists the trusted panel reads, so the counts match what it shows.
    let label = TRUSTED_WINDOW_APPROVAL;
    let mut items = Vec::new();
    for request in crate::self_update_commands::self_update_pending(state) {
        items.push(PendingApproval::new(
            format!("self-update:{}", request.id),
            "self_update",
            request.bot_id,
            request.project_id,
        ));
    }
    for item in approval_list_pending_impl(state, label).await? {
        items.push(PendingApproval::new(
            format!("package:{}", item.req_id),
            "package",
            item.bot_id,
            None,
        ));
    }
    for item in config_trust_list_pending_impl(state, label).await? {
        items.push(PendingApproval::new(
            format!("config:{}:{}", item.config_path, item.sha256),
            "config",
            item.bot_id.map(|id| id.to_string()),
            item.project_id.map(|id| id.to_string()),
        ));
    }
    for item in workflow_approvals_list_impl(state, label).await? {
        items.push(PendingApproval::new(
            format!("workflow:{}/{}", item.run_id, item.step_id),
            "workflow",
            item.bot_id.map(|id| id.to_string()),
            item.project_id.map(|id| id.to_string()),
        ));
    }
    for item in upstream_prs_pending_impl(state, label)? {
        items.push(PendingApproval::new(
            format!("upstream-pr:{}", item.request_id),
            "upstream_pr",
            None,
            None,
        ));
    }
    for request in access_requests_pending_impl(state, label).await? {
        items.push(PendingApproval::new(
            format!("access:{}", request.id),
            "access",
            request.bot_id,
            request.project_id,
        ));
    }
    let world = state.world_hub.snapshot();
    let bots = world.bots.iter().map(|bot| bot.id.to_string()).collect();
    let projects = world
        .projects
        .iter()
        .map(|project| project.id.to_string())
        .collect();
    keep_known_owners(&mut items, &bots, &projects);
    Ok(items)
}

/// Starts the task that reads the waiting approvals for the tray, the skin and the panel.
pub fn spawn_approval_inbox_watcher(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let items = {
                let state = app.state::<DesktopHostState>();
                pending_approvals(state.inner()).await
            };
            match items {
                Ok(items) => {
                    if crate::tray::set_pending_approvals(items.len()) {
                        let handle = app.clone();
                        if let Err(err) =
                            app.run_on_main_thread(move || crate::tray::refresh_tray(&handle))
                        {
                            tracing::warn!(error = %err, "failed to schedule tray refresh");
                        }
                    }
                    crate::approval_panel::set_pending(&app, items);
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

    fn item(bot: Option<&str>, project: Option<&str>) -> PendingApproval {
        PendingApproval::new(
            "k".to_owned(),
            "package",
            bot.map(str::to_owned),
            project.map(str::to_owned),
        )
    }

    fn chat(bot: &str, project: Option<&str>) -> SlotSubject {
        SlotSubject {
            bot_id: Some(bot.to_owned()),
            project_id: project.map(str::to_owned),
            packages: false,
        }
    }

    #[test]
    fn an_item_of_a_bot_shows_only_in_the_chat_of_that_bot() {
        let with_project = item(Some("b1"), Some("p1"));
        assert!(with_project.belongs_to(&chat("b1", Some("p1"))));
        assert!(with_project.belongs_to(&chat("b1", None)));
        assert!(!with_project.belongs_to(&chat("b1", Some("p2"))));
        assert!(!with_project.belongs_to(&chat("b2", Some("p1"))));

        let any_project = item(Some("b1"), None);
        assert!(any_project.belongs_to(&chat("b1", Some("p2"))));
        assert!(!any_project.belongs_to(&SlotSubject {
            packages: true,
            ..SlotSubject::default()
        }));
    }

    #[test]
    fn an_item_of_a_project_shows_in_every_chat_of_that_project() {
        let project_item = item(None, Some("p1"));
        assert!(project_item.belongs_to(&chat("b1", Some("p1"))));
        assert!(project_item.belongs_to(&SlotSubject {
            project_id: Some("p1".to_owned()),
            ..SlotSubject::default()
        }));
        assert!(!project_item.belongs_to(&chat("b1", Some("p2"))));
        assert!(!project_item.belongs_to(&chat("b1", None)));
    }

    #[test]
    fn an_item_with_no_owner_shows_in_the_packages_view_only() {
        let ownerless = item(None, None);
        assert!(ownerless.belongs_to(&SlotSubject {
            packages: true,
            ..SlotSubject::default()
        }));
        assert!(!ownerless.belongs_to(&chat("b1", Some("p1"))));
        assert!(!ownerless.belongs_to(&SlotSubject::default()));
    }

    #[test]
    fn an_item_of_an_unknown_bot_moves_to_a_context_that_exists() {
        let bots = HashSet::from(["b1".to_owned()]);
        let projects = HashSet::from(["p1".to_owned()]);
        let mut items = vec![
            item(Some("b1"), Some("p1")),
            item(Some("gone"), Some("p1")),
            item(Some("gone"), Some("gone")),
        ];
        keep_known_owners(&mut items, &bots, &projects);
        assert_eq!(items[0], item(Some("b1"), Some("p1")));
        assert_eq!(items[1], item(None, Some("p1")));
        assert_eq!(items[2], item(None, None));
    }
}
