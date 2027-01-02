//! Window lifecycle, multi-monitor Retina coordinate clamping, Linux Wayland fallback,
//! and FPS power throttling (`T6.2`, `T8.1`, `NFR-S5`).

use crate::error::Result;
use crate::hit_test::{
    resolve_linux_click_through_mode, ClickThroughMode, HitTestState, LinuxDisplaySession, Rect,
};
use bs_plugins::{ExtensionManifest, WindowConfig};
use serde::Serialize;
use std::sync::{Arc, Mutex, RwLock};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

/// Minimum visible intersection width/height in logical pixels (`80x80` per `FR-U14`).
pub const MIN_VISIBLE_WINDOW_PX: f64 = 80.0;

/// Event name emitted to the active skin when power/occlusion target FPS changes.
pub const EVENT_POWER_THROTTLE: &str = "bs://power-throttle";

/// Event name emitted when World Graph deltas arrive.
pub const EVENT_WORLD_DELTA: &str = "bs://world-delta";

/// Event name emitted with a full `WorldSnapshot` when the delta stream lagged and deltas were
/// lost; the skin replaces its world state with it (review-3 R21).
pub const EVENT_WORLD_RESYNC: &str = "bs://world-resync";

/// Skin the `"main-skin"` window loaded last (set by [`open_or_recreate_main_skin_window`]).
static MAIN_WINDOW_SKIN: Mutex<Option<String>> = Mutex::new(None);

fn loaded_main_skin() -> Option<String> {
    MAIN_WINDOW_SKIN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// `true` when the main window must load the active skin again: it shows another skin, or
/// none is known.
pub fn main_window_needs_reload(loaded_skin: Option<&str>, active_skin: &str) -> bool {
    loaded_skin != Some(active_skin)
}

/// Brings the main window back as the user left it: tray *Show* and the Dock icon
/// (review-3 U19). It keeps the size, position and page (drafts, drawers, scroll) and only
/// loads the skin again when the active skin changed since the window loaded it, or creates
/// the window when there is none.
pub fn show_main_window(app: &AppHandle) -> Result<()> {
    let Some(state) = app.try_state::<crate::state::DesktopHostState>() else {
        return Ok(());
    };
    let active = state.active_skin_id();
    if let Some(existing) = app.get_webview_window(crate::ipc_commands::MAIN_SKIN_WINDOW_LABEL) {
        if !main_window_needs_reload(loaded_main_skin().as_deref(), &active) {
            let _ = existing.unminimize();
            let _ = existing.show();
            let _ = existing.set_focus();
            clamp_main_window_if_needed(&existing);
            return Ok(());
        }
    }
    let manifest = state.resolve_skin_manifest(&active).ok().flatten();
    open_or_recreate_main_skin_window(app, manifest.as_ref(), &state.hit_test_state, None)
}

/// Logical work-area bounds of an active display monitor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorWorkArea {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale_factor: f64,
    pub is_primary: bool,
}

impl MonitorWorkArea {
    /// Converts physical pixel monitor coordinates/size into logical pixels using `scale_factor`.
    pub fn from_physical(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_factor: f64,
        is_primary: bool,
    ) -> Self {
        let scale = if scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            x: f64::from(x) / scale,
            y: f64::from(y) / scale,
            width: f64::from(width) / scale,
            height: f64::from(height) / scale,
            scale_factor: scale,
            is_primary,
        }
    }
}

/// Payload emitted on `"bs://power-throttle"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PowerThrottleEvent {
    pub target_fps: u8,
    pub on_battery: bool,
    pub occluded: bool,
    pub idle_secs: u64,
}

/// Ensures at least `min_visible_px` x `min_visible_px` logical pixels of `win_rect` intersect
/// an active monitor's work area. If stranded off-screen (e.g., external monitor unplugged),
/// re-centers smoothly onto the primary monitor (`FR-U14`).
pub fn clamp_window_to_monitors(
    win_rect: Rect,
    monitors: &[MonitorWorkArea],
    min_visible_px: f64,
) -> [f64; 2] {
    if monitors.is_empty() {
        return [win_rect.x, win_rect.y];
    }

    let req_w = min_visible_px.min(win_rect.width.max(1.0));
    let req_h = min_visible_px.min(win_rect.height.max(1.0));

    let has_sufficient_overlap = monitors.iter().any(|m| {
        let ix1 = win_rect.x.max(m.x);
        let iy1 = win_rect.y.max(m.y);
        let ix2 = (win_rect.x + win_rect.width).min(m.x + m.width);
        let iy2 = (win_rect.y + win_rect.height).min(m.y + m.height);
        (ix2 - ix1) >= req_w && (iy2 - iy1) >= req_h
    });

    if has_sufficient_overlap {
        return [win_rect.x, win_rect.y];
    }

    let primary = monitors
        .iter()
        .find(|m| m.is_primary)
        .unwrap_or(&monitors[0]);

    let centered_x = primary.x + ((primary.width - win_rect.width) / 2.0).max(0.0);
    let centered_y = primary.y + ((primary.height - win_rect.height) / 2.0).max(0.0);

    let max_x = primary.x + (primary.width - req_w).max(0.0);
    let max_y = primary.y + (primary.height - req_h).max(0.0);

    [
        centered_x.clamp(primary.x, max_x),
        centered_y.clamp(primary.y, max_y),
    ]
}

/// Computes adaptive target animation FPS (`0` if occluded, `15` if on battery or idle >= 30s, `60` otherwise).
pub const fn compute_target_fps(on_battery: bool, occluded: bool, idle_secs: u64) -> u8 {
    if occluded {
        0
    } else if on_battery || idle_secs >= 30 {
        15
    } else {
        60
    }
}

/// Seconds since the last keyboard or mouse input in this login session (macOS); `0` elsewhere.
pub fn user_idle_secs() -> u64 {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
        }
        // kCGEventSourceStateCombinedSessionState = 0, kCGAnyInputEventType = !0.
        // SAFETY: a pure query with constant arguments.
        let secs = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) };
        if secs.is_finite() && secs > 0.0 {
            return secs as u64;
        }
        0
    }
    #[cfg(not(target_os = "macos"))]
    {
        0
    }
}

/// Whether the main skin window cannot be seen: hidden, minimized, or not open. (Being covered
/// by other windows is not detected.)
pub fn main_skin_occluded(app: &AppHandle) -> bool {
    match app.get_webview_window("main-skin") {
        Some(win) => !win.is_visible().unwrap_or(true) || win.is_minimized().unwrap_or(false),
        None => true,
    }
}

/// Emits `"bs://power-throttle"` to `"main-skin"` if open.
pub fn emit_power_throttle(
    app: &AppHandle,
    on_battery: bool,
    occluded: bool,
    idle_secs: u64,
) -> u8 {
    let target_fps = compute_target_fps(on_battery, occluded, idle_secs);
    let payload = PowerThrottleEvent {
        target_fps,
        on_battery,
        occluded,
        idle_secs,
    };
    if let Some(win) = app.get_webview_window("main-skin") {
        let _ = win.emit(EVENT_POWER_THROTTLE, payload);
    }
    target_fps
}

/// Live event sent to `main-skin` after an approved skin package change (`T5.5`).
pub const EVENT_SKIN_RELOAD: &str = "bs://skin-reload";

/// Handles an approved package change: for a skin (or bundle) package, sends
/// [`EVENT_SKIN_RELOAD`] to `main-skin`; when it is the active skin, also reloads the window so
/// the new files are used. Running sessions are not touched.
pub fn handle_package_reload(app: &AppHandle, notification: &bs_core::ReloadNotification) {
    let bs_core::ReloadNotification::PackageHotReloaded {
        package_id, kind, ..
    } = notification;
    if !matches!(
        kind,
        bs_plugins::ExtensionKind::Skin | bs_plugins::ExtensionKind::Bundle
    ) {
        return;
    }
    let Some(win) = app.get_webview_window(crate::ipc_commands::MAIN_SKIN_WINDOW_LABEL) else {
        return;
    };
    let _ = win.emit(EVENT_SKIN_RELOAD, notification);
    let active = app
        .try_state::<crate::state::DesktopHostState>()
        .is_some_and(|state| state.active_skin_id() == *package_id);
    if active {
        if let Err(err) = win.reload() {
            tracing::warn!(package = %package_id, error = %err, "could not reload the skin window");
        } else {
            tracing::info!(package = %package_id, "skin window reloaded after an approved change");
        }
    }
}

/// Collects active monitors from `win` as logical [`MonitorWorkArea`] values.
pub fn collect_monitor_work_areas(win: &WebviewWindow) -> Vec<MonitorWorkArea> {
    let primary_name = win
        .primary_monitor()
        .ok()
        .flatten()
        .and_then(|m| m.name().map(ToOwned::to_owned));

    let Ok(monitors) = win.available_monitors() else {
        return Vec::new();
    };

    monitors
        .into_iter()
        .enumerate()
        .map(|(idx, m)| {
            let area = m.work_area();
            let is_primary = match (&primary_name, m.name()) {
                (Some(p), Some(n)) => p == n,
                _ => idx == 0,
            };
            MonitorWorkArea::from_physical(
                area.position.x,
                area.position.y,
                area.size.width,
                area.size.height,
                m.scale_factor(),
                is_primary,
            )
        })
        .collect()
}

/// Clamps a saved logical `[width, height]` to fit within the monitor containing `pos` (or the
/// primary monitor), while respecting `[min_width, min_height]`.
pub fn clamp_window_size_to_monitors(
    size: [f64; 2],
    min_size: [f64; 2],
    monitors: &[MonitorWorkArea],
    pos: Option<[f64; 2]>,
) -> [f64; 2] {
    let min_w = min_size[0].max(0.0);
    let min_h = min_size[1].max(0.0);
    let mut w = size[0].max(min_w);
    let mut h = size[1].max(min_h);
    if monitors.is_empty() {
        return [w, h];
    }
    let target = pos
        .and_then(|[x, y]| {
            monitors
                .iter()
                .find(|m| x >= m.x && x < m.x + m.width && y >= m.y && y < m.y + m.height)
        })
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .unwrap_or(&monitors[0]);
    w = w.min(target.width.max(min_w));
    h = h.min(target.height.max(min_h));
    [w, h]
}

/// Clamps `win`'s size and position against active monitors if too large or stranded off-screen.
pub fn clamp_window_if_needed(win: &WebviewWindow, min_size: [f64; 2]) {
    let monitors = collect_monitor_work_areas(win);
    if monitors.is_empty() {
        return;
    }
    let (Ok(pos), Ok(size), Ok(scale)) =
        (win.outer_position(), win.inner_size(), win.scale_factor())
    else {
        return;
    };
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let cur_pos = [f64::from(pos.x) / scale, f64::from(pos.y) / scale];
    let cur_size = [
        f64::from(size.width) / scale,
        f64::from(size.height) / scale,
    ];
    let [clamped_w, clamped_h] =
        clamp_window_size_to_monitors(cur_size, min_size, &monitors, Some(cur_pos));
    if (clamped_w - cur_size[0]).abs() > 1.0 || (clamped_h - cur_size[1]).abs() > 1.0 {
        let _ = win.set_size(LogicalSize::new(clamped_w, clamped_h));
    }
    let rect = Rect::new(cur_pos[0], cur_pos[1], clamped_w, clamped_h);
    let [clamped_x, clamped_y] = clamp_window_to_monitors(rect, &monitors, MIN_VISIBLE_WINDOW_PX);
    if (clamped_x - rect.x).abs() > 1.0 || (clamped_y - rect.y).abs() > 1.0 {
        let _ = win.set_position(LogicalPosition::new(clamped_x, clamped_y));
    }
}

/// Clamps `"main-skin"` position and size against active monitors if stranded off-screen.
pub fn clamp_main_window_if_needed(win: &WebviewWindow) {
    clamp_window_if_needed(win, [0.0, 0.0]);
}

/// Effective window decoration, transparency, and click-through behavior (`NFR-S5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveWindowBehavior {
    pub click_through_mode: ClickThroughMode,
    pub click_through_enabled: bool,
    pub decorations: bool,
    pub transparent: bool,
}

/// Resolves effective window behavior for `win_cfg` under a [`LinuxDisplaySession`] (`NFR-S5`).
///
/// On Wayland (`WAYLAND_DISPLAY` set) when a skin requests `polygon_hit_test`, cleanly applies
/// a rectangular decorated fallback (`WaylandRectangularFallback`) so transparent skins do not
/// create unclickable windows.
pub fn resolve_linux_window_behavior(
    win_cfg: &WindowConfig,
    session: LinuxDisplaySession,
) -> EffectiveWindowBehavior {
    let mode = resolve_linux_click_through_mode(session, win_cfg.polygon_hit_test);
    match mode {
        ClickThroughMode::PolygonHitTest => EffectiveWindowBehavior {
            click_through_mode: mode,
            click_through_enabled: true,
            decorations: win_cfg.decorations,
            transparent: win_cfg.transparent,
        },
        ClickThroughMode::WaylandRectangularFallback => EffectiveWindowBehavior {
            click_through_mode: mode,
            click_through_enabled: false,
            decorations: true,
            transparent: false,
        },
        ClickThroughMode::Disabled => EffectiveWindowBehavior {
            click_through_mode: mode,
            click_through_enabled: false,
            decorations: win_cfg.decorations,
            transparent: win_cfg.transparent,
        },
    }
}

fn resolve_host_window_behavior(win_cfg: &WindowConfig) -> EffectiveWindowBehavior {
    #[cfg(target_os = "linux")]
    {
        resolve_linux_window_behavior(win_cfg, LinuxDisplaySession::detect_current())
    }
    #[cfg(not(target_os = "linux"))]
    {
        if win_cfg.polygon_hit_test {
            EffectiveWindowBehavior {
                click_through_mode: ClickThroughMode::PolygonHitTest,
                click_through_enabled: true,
                decorations: win_cfg.decorations,
                transparent: win_cfg.transparent,
            }
        } else {
            EffectiveWindowBehavior {
                click_through_mode: ClickThroughMode::Disabled,
                click_through_enabled: false,
                decorations: win_cfg.decorations,
                transparent: win_cfg.transparent,
            }
        }
    }
}

/// Logical `(x, y)` inset for the macOS traffic-light window controls, vertically centered in
/// the 38px integrated app title bar shared by `"main-skin"` and `"core-settings"`.
#[cfg(target_os = "macos")]
pub const MACOS_TRAFFIC_LIGHT_INSET: (f64, f64) = (14.0, 18.0);

/// Resolves the window title for `"main-skin"`: explicit `[window].title` when non-empty,
/// otherwise `"Bot Swarm"`.
pub fn resolve_main_window_title(win_cfg: &WindowConfig) -> String {
    win_cfg
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("Bot Swarm")
        .to_owned()
}

/// Returns `true` when a top-level WebView navigation stays inside Bot Swarm's own `skin://`
/// pages (or `about:blank`). External URLs must never replace the app UI.
pub fn should_allow_webview_navigation(url: &tauri::Url) -> bool {
    match url.scheme() {
        "skin" => true,
        "about" => url.as_str() == "about:blank",
        "http" | "https" => url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("skin.localhost")),
        _ => false,
    }
}

/// Opens an external WebView link (`http://`, `https://`, `mailto:`) in the user's default
/// browser. Unsafe schemes are silently ignored.
pub fn handle_webview_external_url(url: &tauri::Url) {
    if let Ok(validated) = crate::ipc_commands::validate_external_url(url.as_str()) {
        if let Err(err) = crate::ipc_commands::spawn_default_browser(&validated) {
            tracing::warn!(url = %validated, error = %err, "could not open external link in browser");
        }
    }
}

/// Opens, focuses, or recreates `"main-skin"` for `manifest` (applying `WindowConfig` and hit-test state).
pub fn open_or_recreate_main_skin_window(
    app: &AppHandle,
    manifest: Option<&ExtensionManifest>,
    hit_test_state: &Arc<RwLock<HitTestState>>,
    saved_pos: Option<[f64; 2]>,
) -> Result<()> {
    // `skin://active/` serves the active skin: that is what the window shows after this call.
    let loading_skin = manifest.map(|m| m.id.clone()).or_else(|| {
        app.try_state::<crate::state::DesktopHostState>()
            .map(|state| state.active_skin_id())
    });
    let previous_skin = loaded_main_skin();

    // Before switching away from another skin in an existing window, capture its live geometry.
    if let (Some(existing), Some(prev_id), Some(state)) = (
        app.get_webview_window("main-skin"),
        previous_skin.as_deref(),
        app.try_state::<crate::state::DesktopHostState>(),
    ) {
        if loading_skin.as_deref() != Some(prev_id) {
            let prev_geom = state.window_geometry(prev_id);
            if let Some(geom) =
                crate::ui_state::capture_window_geometry(&existing, prev_geom.as_ref())
            {
                state.set_window_geometry_in_memory(prev_id, geom);
            }
        }
    }

    let saved_geom = loading_skin.as_deref().and_then(|skin_id| {
        app.try_state::<crate::state::DesktopHostState>()
            .and_then(|state| state.window_geometry(skin_id))
    });
    // Without an explicit position, use the one saved for this skin (if any).
    let saved_pos = saved_pos.or_else(|| saved_geom.as_ref().and_then(|g| g.position()));
    let win_cfg = manifest
        .and_then(|m| m.window.as_ref())
        .cloned()
        .unwrap_or_default();
    let behavior = resolve_host_window_behavior(&win_cfg);
    let title = resolve_main_window_title(&win_cfg);
    let min_w = f64::from(win_cfg.min_width.unwrap_or(0));
    let min_h = f64::from(win_cfg.min_height.unwrap_or(0));
    let [width, height] = match saved_geom.as_ref().and_then(|g| g.size()) {
        Some([w, h]) => [w.max(min_w), h.max(min_h)],
        None => [
            f64::from(win_cfg.width.unwrap_or(1180)),
            f64::from(win_cfg.height.unwrap_or(780)),
        ],
    };
    let restore_maximized =
        behavior.decorations && saved_geom.as_ref().is_some_and(|g| g.maximized);
    *MAIN_WINDOW_SKIN.lock().unwrap_or_else(|p| p.into_inner()) = loading_skin;

    {
        let mut guard = hit_test_state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.click_through_enabled = behavior.click_through_enabled;
        guard.last_ignored = None;
        if !behavior.click_through_enabled {
            guard.polygons.clear();
        }
    }

    if let Some(existing) = app.get_webview_window("main-skin") {
        if existing.is_maximized().unwrap_or(false) {
            let _ = existing.unmaximize();
        }
        let _ = existing.set_title(&title);
        let _ = existing.set_decorations(behavior.decorations);
        #[cfg(target_os = "macos")]
        if behavior.decorations {
            let _ = existing.set_title_bar_style(tauri::TitleBarStyle::Overlay);
        }
        let _ = existing.set_always_on_top(win_cfg.always_on_top);
        let _ = existing.set_size(LogicalSize::new(width, height));
        if let Some([x, y]) = saved_pos {
            let _ = existing.set_position(LogicalPosition::new(x, y));
        }
        if !behavior.click_through_enabled {
            let _ = existing.set_ignore_cursor_events(false);
        }
        let target_url: tauri::Url = "skin://active/index.html"
            .parse()
            .map_err(|e: url::ParseError| crate::error::DesktopError::Tauri(e.to_string()))?;
        let _ = existing.navigate(target_url);
        let _ = existing.show();
        let _ = existing.set_focus();
        clamp_window_if_needed(&existing, [min_w, min_h]);
        if restore_maximized {
            let _ = existing.maximize();
        }
        return Ok(());
    }

    let url: tauri::Url = "skin://active/index.html"
        .parse()
        .map_err(|e: url::ParseError| crate::error::DesktopError::Tauri(e.to_string()))?;

    let mut builder = WebviewWindowBuilder::new(app, "main-skin", WebviewUrl::External(url))
        .title(title)
        .inner_size(width, height)
        .decorations(behavior.decorations)
        .transparent(behavior.transparent)
        .always_on_top(win_cfg.always_on_top)
        .on_navigation(|target_url| {
            if should_allow_webview_navigation(target_url) {
                return true;
            }
            handle_webview_external_url(target_url);
            false
        })
        .on_new_window(|target_url, _features| {
            handle_webview_external_url(&target_url);
            tauri::webview::NewWindowResponse::Deny
        });

    #[cfg(target_os = "macos")]
    if behavior.decorations {
        builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(LogicalPosition::new(
                MACOS_TRAFFIC_LIGHT_INSET.0,
                MACOS_TRAFFIC_LIGHT_INSET.1,
            ));
    }

    if let (Some(mw), Some(mh)) = (win_cfg.min_width, win_cfg.min_height) {
        builder = builder.min_inner_size(f64::from(mw), f64::from(mh));
    }
    if let Some([x, y]) = saved_pos {
        builder = builder.position(x, y);
    }

    let window = builder.build()?;
    clamp_window_if_needed(&window, [min_w, min_h]);
    if restore_maximized {
        let _ = window.maximize();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::main_window_needs_reload;

    #[test]
    fn main_window_title_defaults_to_bot_swarm() {
        assert_eq!(
            resolve_main_window_title(&WindowConfig::default()),
            "Bot Swarm"
        );
        assert_eq!(
            resolve_main_window_title(&WindowConfig {
                title: Some("   ".to_owned()),
                ..WindowConfig::default()
            }),
            "Bot Swarm"
        );
        assert_eq!(
            resolve_main_window_title(&WindowConfig {
                title: Some("Bot Swarm".to_owned()),
                ..WindowConfig::default()
            }),
            "Bot Swarm"
        );
    }

    #[test]
    fn show_reloads_only_for_another_skin() {
        assert!(!main_window_needs_reload(Some("skin.a"), "skin.a"));
        assert!(main_window_needs_reload(Some("skin.a"), "skin.b"));
        assert!(main_window_needs_reload(None, "skin.a"));
    }

    #[test]
    fn idle_time_query_returns_a_sane_value() {
        // Under a year: the query works and is not a garbage value.
        assert!(user_idle_secs() < 365 * 24 * 3600);
        assert_eq!(
            compute_target_fps(false, false, user_idle_secs().min(29)),
            60
        );
    }

    use super::*;

    #[test]
    fn retina_multi_monitor_clamping_recenters_stranded_window() {
        // Primary Retina laptop (2880x1800 physical @ scale 2.0 => 1440x900 logical)
        let primary = MonitorWorkArea::from_physical(0, 0, 2880, 1800, 2.0, true);
        assert_eq!(primary.width, 1440.0);
        assert_eq!(primary.height, 900.0);

        // Window was previously on an unplugged external monitor at x=2200, y=100
        let stranded = Rect::new(2200.0, 100.0, 500.0, 400.0);
        let [cx, cy] = clamp_window_to_monitors(stranded, &[primary], MIN_VISIBLE_WINDOW_PX);

        // Centered on 1440x900 primary logical area: (1440-500)/2 = 470, (900-400)/2 = 250
        assert_eq!(cx, 470.0);
        assert_eq!(cy, 250.0);

        // Window partially overlapping primary (>= 80x80 visible) stays put
        let visible_edge = Rect::new(1340.0, 200.0, 500.0, 400.0);
        assert_eq!(
            clamp_window_to_monitors(visible_edge, &[primary], MIN_VISIBLE_WINDOW_PX),
            [1340.0, 200.0]
        );

        // Window with only 40px visible (< 80px threshold) gets clamped back onto primary
        let barely_visible = Rect::new(1400.0, 200.0, 500.0, 400.0);
        assert_eq!(
            clamp_window_to_monitors(barely_visible, &[primary], MIN_VISIBLE_WINDOW_PX),
            [470.0, 250.0]
        );

        // With external 4K monitor connected (3840x2160 @ scale 2.0 => 1920x1080 at x=1440)
        let external = MonitorWorkArea::from_physical(2880, 0, 3840, 2160, 2.0, false);
        assert_eq!(external.x, 1440.0);
        assert_eq!(
            clamp_window_to_monitors(stranded, &[primary, external], MIN_VISIBLE_WINDOW_PX),
            [2200.0, 100.0]
        );
    }

    #[test]
    fn saved_window_size_clamps_to_smaller_monitor_while_respecting_minimum() {
        let laptop = MonitorWorkArea::from_physical(0, 0, 2880, 1800, 2.0, true);
        // Oversized window saved on a 4K display shrinks to fit the 1440x900 laptop.
        assert_eq!(
            clamp_window_size_to_monitors([2400.0, 1400.0], [760.0, 480.0], &[laptop], None),
            [1440.0, 900.0]
        );
        // Too-small saved size grows up to the manifest minimum.
        assert_eq!(
            clamp_window_size_to_monitors([300.0, 200.0], [760.0, 480.0], &[laptop], None),
            [760.0, 480.0]
        );
        // Normal size stays unchanged.
        assert_eq!(
            clamp_window_size_to_monitors([1200.0, 800.0], [760.0, 480.0], &[laptop], None),
            [1200.0, 800.0]
        );
    }

    #[test]
    fn power_throttle_fps_states() {
        assert_eq!(compute_target_fps(false, false, 0), 60);
        assert_eq!(compute_target_fps(false, false, 29), 60);
        assert_eq!(compute_target_fps(false, false, 30), 15);
        assert_eq!(compute_target_fps(true, false, 0), 15);
        assert_eq!(compute_target_fps(false, true, 0), 0);
        assert_eq!(compute_target_fps(true, true, 120), 0);
    }

    #[test]
    fn linux_window_behavior_applies_wayland_rectangular_fallback() {
        let hud_cfg = WindowConfig {
            transparent: true,
            decorations: false,
            polygon_hit_test: true,
            always_on_top: true,
            ..WindowConfig::default()
        };

        let x11_behavior = resolve_linux_window_behavior(&hud_cfg, LinuxDisplaySession::X11);
        assert_eq!(
            x11_behavior.click_through_mode,
            ClickThroughMode::PolygonHitTest
        );
        assert!(x11_behavior.click_through_enabled);
        assert!(!x11_behavior.decorations);
        assert!(x11_behavior.transparent);

        let wayland_behavior =
            resolve_linux_window_behavior(&hud_cfg, LinuxDisplaySession::Wayland);
        assert_eq!(
            wayland_behavior.click_through_mode,
            ClickThroughMode::WaylandRectangularFallback
        );
        assert!(!wayland_behavior.click_through_enabled);
        assert!(wayland_behavior.decorations);
        assert!(!wayland_behavior.transparent);
    }

    #[test]
    fn webview_navigation_only_allows_internal_skin_pages() {
        let allow = |raw: &str| should_allow_webview_navigation(&tauri::Url::parse(raw).unwrap());
        assert!(allow("skin://active/index.html"));
        assert!(allow("skin://core-trusted/settings.html"));
        assert!(allow("http://skin.localhost/active/index.html"));
        assert!(allow("about:blank"));
        assert!(!allow("https://example.com/docs"));
        assert!(!allow("http://localhost:3000/"));
        assert!(!allow("mailto:user@example.com"));
        assert!(!allow("file:///etc/passwd"));
    }
}
