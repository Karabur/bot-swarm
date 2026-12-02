//! Core-owned `core-providers` window: provider sign-in status, sign-in flows, sign-out.
//!
//! The page is compiled in (`trusted-assets/providers.html`) and served only to the
//! `core-providers` label via `skin://core-trusted/providers.html`. Skins can ask Core to
//! open it (`providers_open_window`) but can never read status or drive a flow.

use crate::error::{DesktopError, Result};
use crate::trusted_ui::TRUSTED_WINDOW_PROVIDERS;
use bs_runtime::{SignInEvent, StepSink};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewUrl, WebviewWindowBuilder};

/// Event carrying a [`SignInEvent`], emitted only to the `core-providers` window.
pub const EVENT_PROVIDER_SIGN_IN: &str = "bs://provider-sign-in";

/// Opens or focuses the Providers & Sign-in window.
pub fn open_or_focus_providers_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_PROVIDERS) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    let url: tauri::Url = "skin://core-trusted/providers.html"
        .parse()
        .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))?;
    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_PROVIDERS, WebviewUrl::External(url))
        .title("Bot Swarm — Providers & Sign-in")
        .inner_size(760.0, 640.0)
        .min_inner_size(560.0, 420.0)
        .center()
        .build()?;
    Ok(())
}

/// A [`StepSink`] that pushes sign-in steps to the `core-providers` window only.
pub fn providers_window_sink(app: &AppHandle) -> StepSink {
    let app = app.clone();
    Arc::new(move |event: SignInEvent| {
        if let Err(err) = app.emit_to(
            EventTarget::webview_window(TRUSTED_WINDOW_PROVIDERS),
            EVENT_PROVIDER_SIGN_IN,
            &event,
        ) {
            tracing::warn!(error = %err, "could not deliver a sign-in step");
        }
    })
}
