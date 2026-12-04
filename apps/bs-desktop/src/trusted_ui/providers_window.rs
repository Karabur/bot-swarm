//! The "Providers & Sign-in" page of the Settings window: provider sign-in status, sign-in
//! flows, sign-out.
//!
//! The page is compiled in (`trusted-assets/providers.html`) and served only to the Settings
//! window via `skin://core-trusted/providers.html`. Skins can ask Core to open it
//! (`providers_open_window`) but can never read status or drive a flow.

use crate::error::Result;
use crate::trusted_ui::settings_window::open_settings_section;
use crate::trusted_ui::{SettingsSection, TRUSTED_WINDOW_SETTINGS};
use bs_runtime::{SignInEvent, StepSink};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, EventTarget};

/// Event carrying a [`SignInEvent`], emitted only to the Settings window.
pub const EVENT_PROVIDER_SIGN_IN: &str = "bs://provider-sign-in";

/// Opens or focuses the Settings window on the Providers & Sign-in page.
pub fn open_or_focus_providers_window(app: &AppHandle) -> Result<()> {
    open_settings_section(app, SettingsSection::Providers)
}

/// A [`StepSink`] that pushes sign-in steps to the Settings window only. A flow starts from
/// the Providers & Sign-in page; no other Settings page listens for its steps.
pub fn providers_window_sink(app: &AppHandle) -> StepSink {
    let app = app.clone();
    Arc::new(move |event: SignInEvent| {
        if let Err(err) = app.emit_to(
            EventTarget::webview_window(TRUSTED_WINDOW_SETTINGS),
            EVENT_PROVIDER_SIGN_IN,
            &event,
        ) {
            tracing::warn!(error = %err, "could not deliver a sign-in step");
        }
    })
}
