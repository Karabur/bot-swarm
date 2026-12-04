//! The "Access & Security" page of the Settings window: answer access requests, manage grants,
//! switch sandbox extensions, set the network mode and store GitHub tokens for Bots.
//!
//! The page is compiled in (`trusted-assets/access.html`) and served only to the Settings
//! window via `skin://core-trusted/access.html`. A GitHub token goes from the page to the
//! vault. Nothing sends a token back to the page.

use crate::access_commands::PendingRequestWatcher;
use crate::error::Result;
use crate::state::DesktopHostState;
use crate::trusted_ui::settings_window::raise_settings_section;
use crate::trusted_ui::SettingsSection;
use bs_storage::ACCESS_STATUS_PENDING;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// How often the app looks for a new access request.
const PENDING_POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// Brings up the Settings window for a waiting access request. A window that shows another
/// page stays on it and marks "Access & Security" in the sidebar.
pub fn open_or_focus_access_window(app: &AppHandle) -> Result<()> {
    raise_settings_section(app, SettingsSection::Access)
}

/// Starts the background task that brings up the Access & Security page when a Bot asks for
/// access.
///
/// The task reads the newest waiting request every 1.5 seconds. [`PendingRequestWatcher`]
/// decides when to open the window, so one request takes the focus only once.
pub fn spawn_pending_request_watcher(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let db = app.state::<DesktopHostState>().db.clone();
        let mut watcher = PendingRequestWatcher::default();
        loop {
            match db
                .access()
                .list_requests(Some(ACCESS_STATUS_PENDING), 1)
                .await
            {
                Ok(records) => {
                    let newest = records
                        .first()
                        .map(|record| (record.created_at_ms, record.id.as_str()));
                    if watcher.observe(newest) {
                        if let Err(err) = open_or_focus_access_window(&app) {
                            tracing::warn!(error = %err, "could not open the Access & Security page");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "could not read the waiting access requests");
                }
            }
            tokio::time::sleep(PENDING_POLL_INTERVAL).await;
        }
    });
}
