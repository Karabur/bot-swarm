//! Core-hosted `Cmd+K` / `Cmd+Shift+Space` Command Palette window (`T6.4`, `FR-S6`).

use crate::error::Result;
use crate::trusted_ui::TRUSTED_WINDOW_PALETTE;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Opens or focuses the isolated Core-hosted `"core-palette"` WebView window.
pub fn open_or_focus_palette_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_PALETTE) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url: tauri::Url = "skin://core-trusted/palette.html"
        .parse()
        .map_err(|e: url::ParseError| crate::error::DesktopError::Tauri(e.to_string()))?;

    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_PALETTE, WebviewUrl::External(url))
        .title("Bot Swarm — Command Palette")
        .inner_size(680.0, 460.0)
        .decorations(false)
        .always_on_top(true)
        .center()
        .build()?;

    Ok(())
}
