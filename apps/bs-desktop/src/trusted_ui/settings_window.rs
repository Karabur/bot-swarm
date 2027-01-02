//! Core-owned `core-settings` window: one window with a sidebar for every Settings page
//! ([`SettingsSection`]): Providers & Sign-in, Access & Security, Sandbox, SSH Keys, Audit Log.
//!
//! The pages are compiled in and served only to the `core-settings` label via
//! `skin://core-trusted/<page>`. A skin can ask Core to open the window; it can never read or
//! change what the window shows.

use crate::error::Result;
use crate::trusted_ui::{SettingsSection, TRUSTED_WINDOW_SETTINGS};
use serde::Serialize;
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewUrl, WebviewWindowBuilder};

/// Event that asks the sidebar to mark a page that needs the user. Only the Settings window
/// gets it.
pub const EVENT_SETTINGS_ATTENTION: &str = "bs://settings-attention";

/// Payload of [`EVENT_SETTINGS_ATTENTION`].
#[derive(Debug, Clone, Serialize)]
struct SettingsAttention {
    /// File name of the page, as in the sidebar links.
    page: &'static str,
}

/// What to do when the Settings window already shows another page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnOtherPage {
    /// Go to the page. Unsaved input on the current page is lost.
    Navigate,
    /// Stay, and mark the page in the sidebar.
    Mark,
}

const SETTINGS_DEFAULT_WIDTH: f64 = 1040.0;
const SETTINGS_DEFAULT_HEIGHT: f64 = 720.0;
const SETTINGS_MIN_WIDTH: f64 = 760.0;
const SETTINGS_MIN_HEIGHT: f64 = 480.0;

fn open(app: &AppHandle, section: Option<SettingsSection>, on_other: OnOtherPage) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_SETTINGS) {
        if let Some(section) = section {
            let current = existing
                .url()
                .ok()
                .as_ref()
                .and_then(SettingsSection::from_url);
            if current != Some(section) {
                match on_other {
                    OnOtherPage::Navigate => {
                        if let Some(state) = app.try_state::<crate::state::DesktopHostState>() {
                            state.remember_settings_section(section);
                        }
                        existing.navigate(section.url()?)?;
                    }
                    OnOtherPage::Mark => {
                        let _ = app.emit_to(
                            EventTarget::webview_window(TRUSTED_WINDOW_SETTINGS),
                            EVENT_SETTINGS_ATTENTION,
                            SettingsAttention {
                                page: section.page(),
                            },
                        );
                    }
                }
            }
        }
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let host_state = app.try_state::<crate::state::DesktopHostState>();
    let target_section = section
        .or_else(|| host_state.as_ref().and_then(|s| s.settings_section()))
        .unwrap_or(SettingsSection::DEFAULT);
    if let Some(state) = &host_state {
        state.remember_settings_section(target_section);
    }
    let saved_geom = host_state
        .as_ref()
        .and_then(|s| s.window_geometry(TRUSTED_WINDOW_SETTINGS));
    let [width, height] = match saved_geom.as_ref().and_then(|g| g.size()) {
        Some([w, h]) => [w.max(SETTINGS_MIN_WIDTH), h.max(SETTINGS_MIN_HEIGHT)],
        None => [SETTINGS_DEFAULT_WIDTH, SETTINGS_DEFAULT_HEIGHT],
    };
    let saved_pos = saved_geom.as_ref().and_then(|g| g.position());
    let restore_maximized = saved_geom.as_ref().is_some_and(|g| g.maximized);

    let url = target_section.url()?;
    let nav_app = app.clone();
    let mut builder =
        WebviewWindowBuilder::new(app, TRUSTED_WINDOW_SETTINGS, WebviewUrl::External(url))
            .title("Bot Swarm — Settings")
            .inner_size(width, height)
            .min_inner_size(SETTINGS_MIN_WIDTH, SETTINGS_MIN_HEIGHT)
            .on_navigation(move |target_url| {
                if crate::window_manager::should_allow_webview_navigation(target_url) {
                    if let (Some(sec), Some(state)) = (
                        SettingsSection::from_url(target_url),
                        nav_app.try_state::<crate::state::DesktopHostState>(),
                    ) {
                        state.remember_settings_section(sec);
                    }
                    return true;
                }
                crate::window_manager::handle_webview_external_url(target_url);
                false
            })
            .on_new_window(|target_url, _features| {
                crate::window_manager::handle_webview_external_url(&target_url);
                tauri::webview::NewWindowResponse::Deny
            });
    if let Some([x, y]) = saved_pos {
        builder = builder.position(x, y);
    } else {
        builder = builder.center();
    }
    #[cfg(target_os = "macos")]
    {
        let (x, y) = crate::window_manager::MACOS_TRAFFIC_LIGHT_INSET;
        builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(x, y));
    }
    let window = builder.build()?;
    crate::window_manager::clamp_window_if_needed(
        &window,
        [SETTINGS_MIN_WIDTH, SETTINGS_MIN_HEIGHT],
    );
    if restore_maximized {
        let _ = window.maximize();
    }
    Ok(())
}

/// Opens or focuses the Settings window. An open window stays on the page it shows.
pub fn open_or_focus_settings_window(app: &AppHandle) -> Result<()> {
    open(app, None, OnOtherPage::Navigate)
}

/// Opens or focuses the Settings window on `section`. Use it when the user asked for the page.
pub fn open_settings_section(app: &AppHandle, section: SettingsSection) -> Result<()> {
    open(app, Some(section), OnOtherPage::Navigate)
}

/// Brings up the Settings window because `section` needs the user, and nobody asked for it.
///
/// A new window opens on the page. An open window on another page stays there, so that the
/// user loses no input and no sign-in flow; the sidebar marks the page instead.
pub fn raise_settings_section(app: &AppHandle, section: SettingsSection) -> Result<()> {
    open(app, Some(section), OnOtherPage::Mark)
}
