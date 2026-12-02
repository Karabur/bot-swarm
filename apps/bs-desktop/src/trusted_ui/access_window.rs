//! Core-owned `core-access` window: answer access requests, manage grants, switch sandbox
//! extensions, set the network mode and store GitHub tokens for Bots.
//!
//! The page is compiled in (`trusted-assets/access.html`) and served only to the `core-access`
//! label via `skin://core-trusted/access.html`. A GitHub token goes from the page to the
//! vault. Nothing sends a token back to the page.

use crate::access_commands::PendingRequestWatcher;
use crate::error::{DesktopError, Result};
use crate::state::DesktopHostState;
use crate::trusted_ui::TRUSTED_WINDOW_ACCESS;
use bs_storage::ACCESS_STATUS_PENDING;
use std::time::Duration;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// How often the app looks for a new access request.
const PENDING_POLL_INTERVAL: Duration = Duration::from_millis(1500);

/// Opens or focuses the isolated Core-only `"core-access"` WebView window.
pub fn open_or_focus_access_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_ACCESS) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url: tauri::Url = "skin://core-trusted/access.html"
        .parse()
        .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))?;

    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_ACCESS, WebviewUrl::External(url))
        .title("Bot Swarm — Access & Security")
        .inner_size(900.0, 760.0)
        .min_inner_size(640.0, 480.0)
        .center()
        .build()?;
    Ok(())
}

/// Starts the background task that brings up the Access & Security window when a Bot asks for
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
                            tracing::warn!(error = %err, "could not open the Access & Security window");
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
