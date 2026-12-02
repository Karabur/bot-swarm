//! Core-owned `core-ssh-keys` window: create, replace and delete Bot Swarm-owned SSH keys, and
//! copy their public keys.
//!
//! The page is compiled in (`trusted-assets/ssh-keys.html`) and served only to the
//! `core-ssh-keys` label via `skin://core-trusted/ssh-keys.html`. Only public keys and
//! fingerprints reach the page; a private key never leaves the vault for it.

use crate::error::{DesktopError, Result};
use crate::trusted_ui::TRUSTED_WINDOW_SSH_KEYS;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// Opens or focuses the isolated Core-only `"core-ssh-keys"` WebView window.
pub fn open_or_focus_ssh_keys_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_SSH_KEYS) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url: tauri::Url = "skin://core-trusted/ssh-keys.html"
        .parse()
        .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))?;

    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_SSH_KEYS, WebviewUrl::External(url))
        .title("Bot Swarm — SSH Keys")
        .inner_size(820.0, 680.0)
        .min_inner_size(600.0, 440.0)
        .center()
        .build()?;
    Ok(())
}
