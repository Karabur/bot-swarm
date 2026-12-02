//! Core-owned `core-settings` window: sandbox deny list and CLI run mode (`SEC-U2`).

use crate::error::{DesktopError, Result};
use crate::trusted_ui::TRUSTED_WINDOW_SETTINGS;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Opens or focuses the isolated Core-only `"core-settings"` WebView window.
pub fn open_or_focus_settings_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_SETTINGS) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url: tauri::Url = "skin://core-trusted/settings.html"
        .parse()
        .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))?;

    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_SETTINGS, WebviewUrl::External(url))
        .title("Bot Swarm — Settings")
        .inner_size(860.0, 680.0)
        .min_inner_size(640.0, 480.0)
        .center()
        .build()?;
    Ok(())
}
