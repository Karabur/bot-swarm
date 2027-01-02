//! Persistent desktop UI state (`<home>/ui-state.json`).
//!
//! Stores what the user left open so the next launch restores it:
//! - the active skin ID,
//! - per-skin main window position, size, and maximized state (plus the Settings window's),
//! - the last Settings page viewed,
//! - skin-owned UI state entries (open view, side panels, sidebar groups, unsent drafts, etc.).
//!
//! Changes are kept in memory immediately, saved with a short debounce while the app runs, and
//! flushed synchronously on every exit path (Quit, Restart to Update, Self-Update, Cmd+Q).

use crate::error::{DesktopError, Result};
use crate::ipc_commands::require_main_skin_window;
use crate::state::{load_window_positions, DesktopHostState, WINDOW_POSITIONS_FILE};
use crate::trusted_ui::{SettingsSection, TRUSTED_WINDOW_SETTINGS};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

/// Event emitted to `"main-skin"` during shutdown so the WebView flushes any debounced UI state.
pub const EVENT_UI_STATE_FLUSH: &str = "bs://ui-state-flush";

/// File in the Bot Swarm home that stores UI state across restarts.
pub const UI_STATE_FILE: &str = "ui-state.json";

/// Minimum saved window dimension (logical px) considered valid.
const MIN_SAVED_WINDOW_DIM: f64 = 50.0;

/// Maximum number of skin UI state keys accepted from the main skin window.
pub const MAX_SKIN_STATE_KEYS: usize = 256;

/// Maximum length (bytes) of a single skin UI state key.
pub const MAX_SKIN_STATE_KEY_LEN: usize = 128;

/// Maximum serialized size (bytes) of the `skin_state` map.
pub const MAX_SKIN_STATE_BYTES: usize = 256 * 1024;

/// Logical position, size, and maximized state of a desktop window.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowGeometry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maximized: bool,
}

impl WindowGeometry {
    /// Logical `(x, y)` position if both coordinates are present and finite.
    pub fn position(&self) -> Option<[f64; 2]> {
        match (self.x, self.y) {
            (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some([x, y]),
            _ => None,
        }
    }

    /// Logical `(width, height)` size if both dimensions are present, finite, and usable.
    pub fn size(&self) -> Option<[f64; 2]> {
        match (self.width, self.height) {
            (Some(w), Some(h))
                if w.is_finite()
                    && h.is_finite()
                    && w >= MIN_SAVED_WINDOW_DIM
                    && h >= MIN_SAVED_WINDOW_DIM =>
            {
                Some([w, h])
            }
            _ => None,
        }
    }

    /// Removes non-finite coordinates and unusable dimensions.
    pub fn sanitize(&mut self) {
        if self.x.is_some_and(|v| !v.is_finite()) || self.y.is_some_and(|v| !v.is_finite()) {
            self.x = None;
            self.y = None;
        }
        if self
            .width
            .is_some_and(|v| !v.is_finite() || v < MIN_SAVED_WINDOW_DIM)
            || self
                .height
                .is_some_and(|v| !v.is_finite() || v < MIN_SAVED_WINDOW_DIM)
        {
            self.width = None;
            self.height = None;
        }
    }

    /// `true` when this entry carries no position, size, or maximized flag.
    pub fn is_empty(&self) -> bool {
        self.position().is_none() && self.size().is_none() && !self.maximized
    }
}

/// Complete persisted UI state saved under `<home>/ui-state.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedUiState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_skin_id: Option<String>,
    /// Logical window geometry keyed by skin ID (for `"main-skin"`) or trusted window label
    /// (e.g. `"core-settings"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub windows: BTreeMap<String, WindowGeometry>,
    /// Last Settings page viewed in `"core-settings"` (page filename, e.g. `"settings.html"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_section: Option<String>,
    /// Skin-owned UI state entries (selected view, side panels, sidebar groups, drafts, etc.).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skin_state: BTreeMap<String, serde_json::Value>,
}

impl PersistedUiState {
    /// Cleans out invalid geometry entries and empty strings.
    pub fn sanitize(&mut self) {
        if self
            .active_skin_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            self.active_skin_id = None;
        }
        if self
            .settings_section
            .as_deref()
            .is_some_and(|p| SettingsSection::from_page(p).is_none())
        {
            self.settings_section = None;
        }
        for geom in self.windows.values_mut() {
            geom.sanitize();
        }
        self.windows.retain(|_, geom| !geom.is_empty());
    }
}

/// Loads persisted UI state from `<home>/ui-state.json`, migrating any saved positions from the
/// legacy `<home>/window-positions.json` file when a skin has no position yet.
pub fn load_ui_state(home_dir: &Path) -> PersistedUiState {
    let path = home_dir.join(UI_STATE_FILE);
    let mut state = match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<PersistedUiState>(&raw).unwrap_or_else(|err| {
            tracing::warn!(error = %err, path = %path.display(), "could not parse ui-state.json; using defaults");
            PersistedUiState::default()
        }),
        Err(_) => PersistedUiState::default(),
    };
    state.sanitize();

    // Migrate legacy `window-positions.json` entries without overwriting newer `ui-state.json`
    // geometry.
    let legacy = load_window_positions(&home_dir.join(WINDOW_POSITIONS_FILE));
    for (skin_id, [x, y]) in legacy {
        let entry = state.windows.entry(skin_id).or_default();
        if entry.position().is_none() {
            entry.x = Some(x);
            entry.y = Some(y);
        }
    }
    state
}

/// Writes `state` atomically to `path`.
pub fn save_ui_state(path: &Path, state: &PersistedUiState) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(state)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Reads the current logical geometry of `win`, preserving prior unmaximized bounds when the
/// window is currently maximized or minimized.
pub fn capture_window_geometry(
    win: &WebviewWindow,
    previous: Option<&WindowGeometry>,
) -> Option<WindowGeometry> {
    if win.is_minimized().unwrap_or(false) {
        return previous.cloned();
    }
    let maximized = win.is_maximized().unwrap_or(false);
    if maximized {
        if let Some(prev) = previous {
            if prev.position().is_some() || prev.size().is_some() {
                let mut kept = prev.clone();
                kept.maximized = true;
                return Some(kept);
            }
        }
    }
    let scale = win
        .scale_factor()
        .ok()
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    let mut geom = previous.cloned().unwrap_or_default();
    if let Ok(pos) = win.outer_position() {
        let logical = pos.to_logical::<f64>(scale);
        if logical.x.is_finite() && logical.y.is_finite() {
            geom.x = Some(logical.x);
            geom.y = Some(logical.y);
        }
    }
    if let Ok(size) = win.inner_size() {
        let logical = size.to_logical::<f64>(scale);
        if logical.width.is_finite()
            && logical.height.is_finite()
            && logical.width >= MIN_SAVED_WINDOW_DIM
            && logical.height >= MIN_SAVED_WINDOW_DIM
        {
            geom.width = Some(logical.width);
            geom.height = Some(logical.height);
        }
    }
    geom.maximized = maximized;
    geom.sanitize();
    (!geom.is_empty()).then_some(geom)
}

/// Captures live window geometries from any open desktop windows and flushes `<home>/ui-state.json`
/// synchronously. Safe to call multiple times during shutdown.
pub fn save_ui_state_on_exit(app: &AppHandle) {
    let Some(state) = app.try_state::<DesktopHostState>() else {
        return;
    };
    if let Some(main_win) = app.get_webview_window(crate::ipc_commands::MAIN_SKIN_WINDOW_LABEL) {
        let _ = main_win.emit(EVENT_UI_STATE_FLUSH, ());
        let skin_id = state.active_skin_id();
        let prev = state.window_geometry(&skin_id);
        if let Some(geom) = capture_window_geometry(&main_win, prev.as_ref()) {
            state.set_window_geometry_in_memory(&skin_id, geom);
        }
    }
    if let Some(settings_win) = app.get_webview_window(TRUSTED_WINDOW_SETTINGS) {
        let prev = state.window_geometry(TRUSTED_WINDOW_SETTINGS);
        if let Some(geom) = capture_window_geometry(&settings_win, prev.as_ref()) {
            state.set_window_geometry_in_memory(TRUSTED_WINDOW_SETTINGS, geom);
        }
        if let Some(section) = settings_win
            .url()
            .ok()
            .as_ref()
            .and_then(SettingsSection::from_url)
        {
            state.set_settings_section_in_memory(section);
        }
    }
    if let Err(err) = state.flush_ui_state() {
        tracing::warn!(error = %err, "could not save UI state on exit");
    }
}

/// Validates and merges skin UI state updates into `map`.
pub fn apply_skin_state_patch(
    map: &mut BTreeMap<String, serde_json::Value>,
    entries: BTreeMap<String, serde_json::Value>,
    remove: Option<Vec<String>>,
) -> Result<()> {
    for key in entries.keys() {
        if key.is_empty() || key.len() > MAX_SKIN_STATE_KEY_LEN {
            return Err(DesktopError::InvalidArgument(format!(
                "UI state key must be 1..={MAX_SKIN_STATE_KEY_LEN} bytes"
            )));
        }
    }

    let mut next = map.clone();
    if let Some(keys) = remove {
        for key in keys {
            next.remove(&key);
        }
    }
    for (key, value) in entries {
        next.insert(key, value);
    }
    if next.len() > MAX_SKIN_STATE_KEYS {
        return Err(DesktopError::InvalidArgument(format!(
            "UI state holds at most {MAX_SKIN_STATE_KEYS} entries"
        )));
    }
    let bytes = serde_json::to_vec(&next)?;
    if bytes.len() > MAX_SKIN_STATE_BYTES {
        return Err(DesktopError::InvalidArgument(format!(
            "UI state exceeds {MAX_SKIN_STATE_BYTES} bytes"
        )));
    }
    *map = next;
    Ok(())
}

/// Returns all stored skin UI state entries.
pub fn ui_state_get_impl(state: &DesktopHostState) -> BTreeMap<String, serde_json::Value> {
    state.skin_state_snapshot()
}

/// Merges `entries` into skin UI state and removes keys listed in `remove`.
pub fn ui_state_set_impl(
    state: &DesktopHostState,
    entries: BTreeMap<String, serde_json::Value>,
    remove: Option<Vec<String>>,
) -> Result<()> {
    state.update_skin_state(entries, remove)
}

/// Returns the stored UI state entries for the main skin window.
#[tauri::command(rename_all = "snake_case")]
pub async fn ui_state_get(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<BTreeMap<String, serde_json::Value>> {
    require_main_skin_window(window.label())?;
    Ok(ui_state_get_impl(state.inner()))
}

/// Merges UI state entries from the main skin window and persists them.
#[tauri::command(rename_all = "snake_case")]
pub async fn ui_state_set(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    entries: BTreeMap<String, serde_json::Value>,
    remove: Option<Vec<String>>,
) -> Result<()> {
    require_main_skin_window(window.label())?;
    ui_state_set_impl(state.inner(), entries, remove)
}
