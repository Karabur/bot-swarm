//! Polygon ray-casting hit-testing and native macOS cursor polling (`T6.2`, `FR-U14`).

use std::sync::{Arc, RwLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

/// Logical-pixel rectangle describing window bounds or monitor work areas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    /// Creates a new logical-pixel rectangle.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Shared hit-testing configuration updated by `skin_set_hit_regions` and skin activation.
#[derive(Debug, Clone, Default)]
pub struct HitTestState {
    /// Whether polygon click-through mode is enabled for the active skin.
    pub click_through_enabled: bool,
    /// Normalized `[0.0..=1.0]` polygons defining opaque interactive UI regions (and holes via even-odd parity).
    pub polygons: Vec<Vec<[f32; 2]>>,
    /// Cached logical-pixel window bounds for polling frequency adaptation.
    pub window_rect: Option<Rect>,
    /// Last applied `ignore_cursor_events` value to avoid redundant OS calls.
    pub last_ignored: Option<bool>,
}

/// Tests whether a 2D point `pt` lies inside `polygon` using ray-casting (supports concave shapes).
///
/// Polygons with fewer than 3 vertices always return `false`.
pub fn point_in_polygon(pt: [f32; 2], polygon: &[[f32; 2]]) -> bool {
    let n = polygon.len();
    if n < 3 {
        return false;
    }

    let [px, py] = pt;
    let mut inside = false;
    let mut j = n - 1;

    for i in 0..n {
        let [xi, yi] = polygon[i];
        let [xj, yj] = polygon[j];

        // Check if horizontal ray from (px, py) to +inf crosses edge (j -> i).
        let crosses_y = (yi > py) != (yj > py);
        if crosses_y {
            let denom = yj - yi;
            if denom.abs() > f32::EPSILON {
                let intersect_x = xi + (py - yi) * (xj - xi) / denom;
                if px < intersect_x {
                    inside = !inside;
                }
            }
        }
        j = i;
    }

    inside
}

/// Determines whether OS cursor events should pass through (`ignore = true`) the transparent window.
///
/// Uses even-odd parity across `polygons` so both disjoint interactive islands and nested
/// `[outer, hole]` cutouts (e.g. a visor hole inside a concave helmet HUD) work uniformly:
/// - `cursor_norm == None` (outside window) -> `true` (click-through)
/// - Odd number of containing polygons -> `false` (opaque hit region, intercept events)
/// - Even number of containing polygons (outside all or inside a hole) -> `true` (click-through)
pub fn should_ignore_cursor(cursor_norm: Option<[f32; 2]>, polygons: &[Vec<[f32; 2]>]) -> bool {
    let Some(pt) = cursor_norm else {
        return true;
    };
    if pt[0] < 0.0 || pt[0] > 1.0 || pt[1] < 0.0 || pt[1] > 1.0 {
        return true;
    }
    if polygons.is_empty() {
        return true;
    }

    let crossings = polygons
        .iter()
        .filter(|poly| point_in_polygon(pt, poly))
        .count();
    crossings % 2 == 0
}

/// Normalizes a logical-pixel cursor position into `[0.0..=1.0]` window coordinates.
///
/// Returns `None` if `cursor_logical` lies outside `win_rect` or `win_rect` has non-positive size.
pub fn normalize_cursor_to_window(cursor_logical: [f64; 2], win_rect: Rect) -> Option<[f32; 2]> {
    if win_rect.width <= 0.0 || win_rect.height <= 0.0 {
        return None;
    }
    let nx = (cursor_logical[0] - win_rect.x) / win_rect.width;
    let ny = (cursor_logical[1] - win_rect.y) / win_rect.height;
    if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
        return None;
    }
    Some([nx as f32, ny as f32])
}

/// Returns the adaptive polling interval in milliseconds (`16ms` ~60 Hz near window bounds,
/// `200ms` 5 Hz when cursor is more than 40 logical pixels outside window bounds).
pub fn compute_poll_interval_ms(cursor_logical: Option<[f64; 2]>, win_rect: Option<Rect>) -> u64 {
    const NEAR_MARGIN_PX: f64 = 40.0;
    const FAST_POLL_MS: u64 = 16; // ~60 Hz
    const SLOW_POLL_MS: u64 = 200; // 5 Hz

    let (Some([cx, cy]), Some(rect)) = (cursor_logical, win_rect) else {
        return SLOW_POLL_MS;
    };

    let near_x = cx >= rect.x - NEAR_MARGIN_PX && cx <= rect.x + rect.width + NEAR_MARGIN_PX;
    let near_y = cy >= rect.y - NEAR_MARGIN_PX && cy <= rect.y + rect.height + NEAR_MARGIN_PX;
    if near_x && near_y {
        FAST_POLL_MS
    } else {
        SLOW_POLL_MS
    }
}

#[cfg(target_os = "macos")]
mod macos_cursor {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *const c_void) -> CGPoint;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    /// Reads the current global cursor position in top-left logical display coordinates via CoreGraphics.
    pub fn global_cursor_position() -> Option<[f64; 2]> {
        // SAFETY: Passing null to CGEventCreate creates a snapshot event for current mouse location;
        // if non-null, we read its CGPoint value and release it immediately via CFRelease.
        unsafe {
            let event = CGEventCreate(std::ptr::null());
            if event.is_null() {
                return None;
            }
            let pt = CGEventGetLocation(event);
            CFRelease(event);
            if pt.x.is_finite() && pt.y.is_finite() {
                Some([pt.x, pt.y])
            } else {
                None
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod macos_cursor {
    pub fn global_cursor_position() -> Option<[f64; 2]> {
        None
    }
}

/// Reads the current global cursor coordinates when supported on the host OS.
pub fn read_global_cursor_pos() -> Option<[f64; 2]> {
    macos_cursor::global_cursor_position()
}

/// Spawns the adaptive `60 Hz` / `5 Hz` cursor hit-test poller for `"main-skin"`.
pub fn spawn_cursor_hit_test_poller(
    app: AppHandle,
    hit_test_state: Arc<RwLock<HitTestState>>,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        loop {
            let (enabled, polygons, last_ignored) = {
                let guard = hit_test_state
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (
                    guard.click_through_enabled,
                    guard.polygons.clone(),
                    guard.last_ignored,
                )
            };

            if enabled {
                if let Some(win) = app.get_webview_window("main-skin") {
                    if let (Ok(pos), Ok(size), Ok(scale)) =
                        (win.outer_position(), win.inner_size(), win.scale_factor())
                    {
                        let scale = if scale > 0.0 { scale } else { 1.0 };
                        let rect = Rect::new(
                            f64::from(pos.x) / scale,
                            f64::from(pos.y) / scale,
                            f64::from(size.width) / scale,
                            f64::from(size.height) / scale,
                        );
                        let active_rect = Some(rect);

                        let cursor = read_global_cursor_pos();
                        let norm = cursor.and_then(|c| normalize_cursor_to_window(c, rect));
                        let ignore = should_ignore_cursor(norm, &polygons);

                        if last_ignored != Some(ignore) {
                            let _ = win.set_ignore_cursor_events(ignore);
                            let _ = win.emit("bs://cursor-hit-state", ignore);
                            if let Ok(mut guard) = hit_test_state.write() {
                                guard.last_ignored = Some(ignore);
                                guard.window_rect = Some(rect);
                            }
                        } else if let Ok(mut guard) = hit_test_state.write() {
                            guard.window_rect = Some(rect);
                        }

                        let interval_ms = compute_poll_interval_ms(cursor, active_rect);
                        tokio::time::sleep(Duration::from_millis(interval_ms)).await;
                        continue;
                    }
                }
            } else if last_ignored == Some(true) {
                if let Some(win) = app.get_webview_window("main-skin") {
                    let _ = win.set_ignore_cursor_events(false);
                }
                if let Ok(mut guard) = hit_test_state.write() {
                    guard.last_ignored = Some(false);
                }
            }

            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Concave U/helmet polygon: outer silhouette with deep visor notch at top-center.
    fn concave_helmet_polygon() -> Vec<[f32; 2]> {
        vec![
            [0.10, 0.90], // bottom-left
            [0.10, 0.15], // top-left
            [0.35, 0.15], // left brow
            [0.35, 0.45], // visor left inner wall
            [0.65, 0.45], // visor bottom
            [0.65, 0.15], // visor right inner wall
            [0.90, 0.15], // top-right
            [0.90, 0.90], // bottom-right
        ]
    }

    #[test]
    fn concave_helmet_polygon_and_hole_hit_testing() {
        let helmet = concave_helmet_polygon();

        // Inside left temple of helmet -> opaque hit
        assert!(point_in_polygon([0.22, 0.30], &helmet));
        // Inside chin/jaw below visor -> opaque hit
        assert!(point_in_polygon([0.50, 0.70], &helmet));
        // Inside concave visor cutout -> NOT inside polygon (click-through!)
        assert!(!point_in_polygon([0.50, 0.30], &helmet));
        // Outside bounding box -> NOT inside
        assert!(!point_in_polygon([0.05, 0.50], &helmet));

        // Add an explicit interior hole (e.g. eye-slit cutout inside chin area)
        let eye_hole = vec![
            [0.35, 0.60],
            [0.65, 0.60],
            [0.65, 0.75],
            [0.35, 0.75],
        ];
        let regions = vec![helmet, eye_hole];

        // Inside helmet solid body -> ignore = false
        assert!(!should_ignore_cursor(Some([0.22, 0.30]), &regions));
        assert!(!should_ignore_cursor(Some([0.50, 0.82]), &regions));

        // Inside concave visor notch -> ignore = true
        assert!(should_ignore_cursor(Some([0.50, 0.30]), &regions));
        // Inside interior hole -> ignore = true
        assert!(should_ignore_cursor(Some([0.50, 0.67]), &regions));
        // Outside window -> ignore = true
        assert!(should_ignore_cursor(None, &regions));
    }

    #[test]
    fn adaptive_poll_rate_switches_between_60hz_and_5hz() {
        let win = Rect::new(100.0, 100.0, 400.0, 300.0);
        // Inside window -> 16ms (~60 Hz)
        assert_eq!(compute_poll_interval_ms(Some([250.0, 200.0]), Some(win)), 16);
        // Within 40px halo -> 16ms
        assert_eq!(compute_poll_interval_ms(Some([65.0, 120.0]), Some(win)), 16);
        // Far outside (>40px away) -> 200ms (5 Hz)
        assert_eq!(compute_poll_interval_ms(Some([20.0, 20.0]), Some(win)), 200);
        assert_eq!(compute_poll_interval_ms(None, Some(win)), 200);
    }

    #[test]
    fn normalize_cursor_handles_bounds() {
        let win = Rect::new(100.0, 200.0, 400.0, 200.0);
        assert_eq!(normalize_cursor_to_window([300.0, 300.0], win), Some([0.5, 0.5]));
        assert_eq!(normalize_cursor_to_window([50.0, 300.0], win), None);
        assert_eq!(normalize_cursor_to_window([300.0, 450.0], win), None);
    }
}
