//! Native OS System Tray safe-mode menu (`T6.3`, `FR-U14`).

use crate::error::{DesktopError, Result};
use crate::ipc_commands::{
    skin_activate_impl, skin_list_available_impl, skin_trust_status_impl, SkinDescriptor,
    SkinTrust, SkinTrustStatus,
};
use crate::live_update::{self, LiveUpdateState, PendingUpdate};
use crate::state::{DesktopHostState, DEFAULT_SKIN_ID};
use crate::trusted_ui::access_window::open_or_focus_access_window;
use crate::trusted_ui::approval_window::open_or_focus_approval_window;
use crate::trusted_ui::palette_window::open_or_focus_palette_window;
use crate::trusted_ui::providers_window::open_or_focus_providers_window;
use crate::trusted_ui::settings_window::open_or_focus_settings_window;
use crate::trusted_ui::ssh_keys_window::open_or_focus_ssh_keys_window;
use crate::trusted_ui::TRUSTED_WINDOW_AUDIT;
use crate::window_manager::{open_or_recreate_main_skin_window, show_main_window};
use bs_plugins::{ExtensionKind, ExtensionPermissions, OverlayResolver};
use bs_proto::{BotState, SessionId, SessionKind, SessionState, WorldSnapshot};
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::menu::{CheckMenuItemBuilder, Menu, MenuBuilder, MenuItemBuilder, SubmenuBuilder};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, Wry};

const MENU_ID_SHOW: &str = "tray_show";
const MENU_ID_PALETTE: &str = "tray_palette";
const MENU_ID_APPROVALS: &str = "tray_approvals";
const MENU_ID_ROLLBACK: &str = "tray_emergency_rollback";
const MENU_ID_PAUSE: &str = "tray_toggle_pause";
const MENU_ID_AUDIT: &str = "tray_audit_log";
const MENU_ID_PROVIDERS: &str = "tray_providers";
const MENU_ID_SSH_KEYS: &str = "tray_ssh_keys";
const MENU_ID_ACCESS: &str = "tray_access";
const MENU_ID_SETTINGS: &str = "tray_settings";
const MENU_ID_QUIT: &str = "tray_quit";
const MENU_ID_VERSION: &str = "tray_version";
const MENU_ID_RESTART_UPDATE: &str = "tray_restart_to_update";
const MENU_ID_RESTART_ERROR: &str = "tray_restart_error";
const TRAY_ID: &str = "bot-swarm-tray";
const SKIN_SWITCH_PREFIX: &str = "skin_switch:";
const MENU_ID_SKIN_TRUST_NOTICE: &str = "tray_skin_trust_notice";
/// How long the second *Quit* (or *Restart to Update*) click is accepted after the first one
/// armed it.
const QUIT_CONFIRM_WINDOW: Duration = Duration::from_secs(15);
/// How long Quit waits for running sessions to stop.
const QUIT_CANCEL_TIMEOUT: Duration = Duration::from_secs(3);
/// How long cancelled turns get to stop on Quit before their agent processes are killed.
const QUIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(6);

/// How the app leaves: Quit, or Restart to Update. Both ask before they stop running tasks and
/// stop sessions the same way (review-3 U20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitKind {
    Quit,
    RestartToUpdate,
}

/// Set by a first *Quit* or *Restart to Update* click while tasks run; a second click on the
/// same item before it passes goes ahead.
static EXIT_ARMED: Mutex<Option<(ExitKind, Instant)>> = Mutex::new(None);

/// Set once sessions are being stopped for an exit; later clicks do nothing.
static EXIT_STARTED: AtomicBool = AtomicBool::new(false);

/// Items the approval window lists now; kept by the approval inbox watcher.
static PENDING_APPROVALS: AtomicUsize = AtomicUsize::new(0);

/// Stores the number of waiting approvals. Returns `true` when it changed.
pub fn set_pending_approvals(count: usize) -> bool {
    PENDING_APPROVALS.swap(count, Ordering::Relaxed) != count
}

/// Number of items the approval window lists, as of the last look.
pub fn pending_approvals() -> usize {
    PENDING_APPROVALS.load(Ordering::Relaxed)
}

/// Label of the tray item that reopens the approval window.
pub fn approvals_label(pending: usize) -> String {
    if pending == 0 {
        "Approvals…".to_owned()
    } else {
        format!("Approvals ({pending} waiting)…")
    }
}

fn exit_armed(kind: ExitKind) -> bool {
    EXIT_ARMED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some_and(|(armed, until)| armed == kind && Instant::now() < until)
}

/// `true` when a click on an exit item only arms it: tasks run and it is not armed yet.
pub const fn exit_needs_confirmation(running_background: usize, armed: bool) -> bool {
    running_background > 0 && !armed
}

fn confirm_suffix(running_background: usize, armed: bool) -> String {
    if armed && running_background > 0 {
        format!(
            " — click again to stop {running_background} running task{}",
            if running_background == 1 { "" } else { "s" }
        )
    } else {
        String::new()
    }
}

/// Sessions that are still running (not finished).
pub fn active_sessions(snapshot: &WorldSnapshot) -> Vec<(SessionId, SessionKind)> {
    snapshot
        .sessions
        .iter()
        .filter(|s| {
            matches!(
                s.state,
                SessionState::Queued
                    | SessionState::Thinking
                    | SessionState::Acting
                    | SessionState::WaitingInput
            )
        })
        .map(|s| (s.id.clone(), s.kind))
        .collect()
}

/// Running `task` and `automation` sessions: Quit asks before it stops them.
pub fn running_background_count(snapshot: &WorldSnapshot) -> usize {
    active_sessions(snapshot)
        .iter()
        .filter(|(_, kind)| matches!(kind, SessionKind::Task | SessionKind::Automation))
        .count()
}

/// Label of the *Quit* item.
pub fn quit_label(running_background: usize, armed: bool) -> String {
    format!(
        "Quit Bot Swarm{}",
        confirm_suffix(running_background, armed)
    )
}

/// Short text next to the tray icon (macOS): empty when idle.
pub const fn tray_title_for_status(status: TrayAggregateStatus) -> &'static str {
    match status {
        TrayAggregateStatus::Idle => "",
        TrayAggregateStatus::Working => "…",
        TrayAggregateStatus::NeedsAttention => "!",
        TrayAggregateStatus::Paused => "‖",
    }
}

/// Aggregate swarm status displayed in the native system tray tooltip/badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAggregateStatus {
    Idle,
    Working,
    NeedsAttention,
    Paused,
}

/// Discovered skin item shown in the native tray *Switch Skin ->* submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinMenuEntry {
    pub id: String,
    pub label: String,
}

/// Computes the aggregate tray status from the sessions and Bots of [`WorldSnapshot`], the
/// number of items in the approval window and the global pause flag (review-3 U10).
///
/// A session that waits for input, a waiting approval or a Bot in error or waiting for config
/// trust needs attention; a queued or running session means work is going on.
pub fn compute_tray_status(
    snapshot: &WorldSnapshot,
    paused: bool,
    pending_approvals: usize,
) -> TrayAggregateStatus {
    if paused {
        return TrayAggregateStatus::Paused;
    }
    let session_waits = snapshot
        .sessions
        .iter()
        .any(|s| s.state == SessionState::WaitingInput);
    let bot_needs_attention = snapshot.bots.iter().any(|b| {
        matches!(
            b.state,
            BotState::NeedsInput | BotState::Error | BotState::PendingConfigTrust
        )
    });
    if pending_approvals > 0 || session_waits || bot_needs_attention {
        return TrayAggregateStatus::NeedsAttention;
    }
    let session_runs = snapshot.sessions.iter().any(|s| {
        matches!(
            s.state,
            SessionState::Queued | SessionState::Thinking | SessionState::Acting
        )
    });
    if session_runs || snapshot.bots.iter().any(|b| b.state == BotState::Working) {
        return TrayAggregateStatus::Working;
    }
    TrayAggregateStatus::Idle
}

/// Text next to the tray icon: the status mark, plus the number of waiting approvals.
pub fn tray_title(status: TrayAggregateStatus, pending_approvals: usize) -> String {
    let mark = tray_title_for_status(status);
    match (pending_approvals, mark.is_empty()) {
        (0, _) => mark.to_owned(),
        (n, true) => n.to_string(),
        (n, false) => format!("{mark} {n}"),
    }
}

/// Returns a human-readable tray tooltip string for `status`.
pub const fn tray_tooltip_for_status(status: TrayAggregateStatus) -> &'static str {
    match status {
        TrayAggregateStatus::Idle => "Bot Swarm — Idle",
        TrayAggregateStatus::Working => "Bot Swarm — Working",
        TrayAggregateStatus::NeedsAttention => "Bot Swarm — Needs Attention",
        TrayAggregateStatus::Paused => "Bot Swarm — Paused",
    }
}

/// Tray tooltip: the status text, the waiting approvals, and a note when a newer build waits
/// for a restart.
pub fn tray_tooltip(
    status: TrayAggregateStatus,
    pending_approvals: usize,
    pending: Option<&PendingUpdate>,
) -> String {
    let mut text = tray_tooltip_for_status(status).to_owned();
    match pending_approvals {
        0 => {}
        1 => text.push_str(" — 1 approval waiting"),
        n => text.push_str(&format!(" — {n} approvals waiting")),
    }
    if let Some(update) = pending {
        text.push_str(&format!(" — Update ready: {}", update.label()));
    }
    text
}

/// Label of the tray item that restarts into a newly installed build.
pub fn restart_to_update_label(
    update: &PendingUpdate,
    running_background: usize,
    armed: bool,
) -> String {
    format!(
        "Restart to Update ({}){}",
        update.label(),
        confirm_suffix(running_background, armed)
    )
}

fn restart_error(app: &AppHandle) -> Option<String> {
    app.try_state::<LiveUpdateState>()
        .and_then(|state| state.restart_error())
}

fn pending_update(app: &AppHandle) -> Option<PendingUpdate> {
    app.try_state::<LiveUpdateState>()
        .and_then(|state| state.pending())
}

/// Discovers skins for the native tray menu, always placing *Classic Dashboard (Safe Default)* first.
pub fn discover_available_skins(overlay: &OverlayResolver) -> Vec<SkinMenuEntry> {
    let mut entries = vec![SkinMenuEntry {
        id: DEFAULT_SKIN_ID.to_owned(),
        label: "Classic Dashboard (Safe Default)".to_owned(),
    }];

    if let Ok(all) = overlay.resolve_all() {
        for pkg in all {
            if pkg.manifest.kind == ExtensionKind::Skin && pkg.id != DEFAULT_SKIN_ID {
                let label = pkg.manifest.name.unwrap_or_else(|| pkg.id.clone());
                entries.push(SkinMenuEntry { id: pkg.id, label });
            }
        }
    }

    entries
}

/// Short permission summary for a skin's menu label: the `[permissions]` kinds it declares.
pub fn permission_summary(perms: &ExtensionPermissions) -> Option<String> {
    let kinds: Vec<&str> = [
        ("exec", perms.exec.is_empty()),
        ("net", perms.net.is_empty()),
        ("fs", perms.fs.is_empty()),
        ("agents", perms.agents.is_empty()),
        ("secrets", perms.secrets.is_empty()),
    ]
    .into_iter()
    .filter(|(_, empty)| !empty)
    .map(|(kind, _)| kind)
    .collect();
    (!kinds.is_empty()).then(|| format!("asks for {}", kinds.join(", ")))
}

/// Tray label of one skin: its name, how far it is trusted and what it asks for (review-3 U13).
pub fn skin_menu_label(skin: &SkinDescriptor) -> String {
    let mut label = format!("{} — {}", skin.name, skin.trust.label());
    if let Some(perms) = permission_summary(&skin.permissions) {
        label.push_str(&format!(", {perms}"));
    }
    label
}

/// Short tray line that says why config saves need approval, if they do (review-3 U13).
pub fn skin_trust_notice_label(status: &SkinTrustStatus) -> Option<&'static str> {
    if !status.config_saves_need_approval {
        return None;
    }
    Some(match (status.main_window_trust, status.tainted) {
        (SkinTrust::ThirdParty, true) if status.active_trust != SkinTrust::ThirdParty => {
            "A third-party skin ran: config saves need approval until restart"
        }
        (SkinTrust::ThirdParty, _) => "Third-party skin: config saves need approval",
        _ => "Local skin override: config saves need approval until restart",
    })
}

/// Emergency recovery action callable directly from the native OS tray even if the active
/// skin WebView is completely broken (`FR-U14`).
///
/// Finds the most recently snapshotted local package (or the active skin), rolls it back via
/// `PackageSnapshotManager::rollback_latest`, and switches active skin back to
/// [`DEFAULT_SKIN_ID`] (`bundled.skin-classic-dashboard`).
pub async fn emergency_rollback_last_local_change(
    state: &DesktopHostState,
) -> Result<Option<String>> {
    let mut candidate_ids = Vec::new();
    let active = state.active_skin_id();
    if active != DEFAULT_SKIN_ID {
        candidate_ids.push(active);
    }
    if state.overlay.local_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&state.overlay.local_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if !name.starts_with('.') && !candidate_ids.iter().any(|id| id == name) {
                            candidate_ids.push(name.to_owned());
                        }
                    }
                }
            }
        }
    }

    let mut latest_pkg: Option<(i64, String)> = None;
    for pkg_id in candidate_ids {
        if let Ok(snaps) = state.db.packages().list_snapshots(&pkg_id).await {
            if let Some(first) = snaps.first() {
                if latest_pkg
                    .as_ref()
                    .is_none_or(|(ts, _)| first.created_at_ms > *ts)
                {
                    latest_pkg = Some((first.created_at_ms, pkg_id));
                }
            }
        }
    }

    let rolled_back_id = if let Some((_, pkg_id)) = latest_pkg {
        state.snapshots.rollback_latest(&pkg_id).await?;
        Some(pkg_id)
    } else {
        None
    };

    // Always restore safe default skin if available, or set active_skin_id to DEFAULT_SKIN_ID.
    if state.overlay.resolve(DEFAULT_SKIN_ID)?.is_some() {
        let _ = skin_activate_impl(state, DEFAULT_SKIN_ID)?;
    } else {
        state.set_active_skin_id(DEFAULT_SKIN_ID.to_owned());
    }

    Ok(rolled_back_id)
}

/// Builds the native Tauri tray menu independently of any WebView JavaScript.
pub fn build_tray_menu(app: &AppHandle, state: &DesktopHostState) -> Result<Menu<Wry>> {
    let version_item = MenuItemBuilder::with_id(
        MENU_ID_VERSION,
        format!(
            "Bot Swarm {}",
            live_update::build_label(live_update::BUILD_ID)
        ),
    )
    .enabled(false)
    .build(app)?;
    let running = running_background_count(&state.world_hub.snapshot());
    let restart_item = pending_update(app)
        .map(|update| {
            MenuItemBuilder::with_id(
                MENU_ID_RESTART_UPDATE,
                restart_to_update_label(&update, running, exit_armed(ExitKind::RestartToUpdate)),
            )
            .build(app)
        })
        .transpose()?;
    // A failed restart is shown where the user clicked, not only in the log.
    let restart_error_item = restart_error(app)
        .map(|reason| {
            MenuItemBuilder::with_id(MENU_ID_RESTART_ERROR, format!("Update failed: {reason}"))
                .enabled(false)
                .build(app)
        })
        .transpose()?;

    let show_item = MenuItemBuilder::with_id(MENU_ID_SHOW, "Show Bot Swarm").build(app)?;
    let approvals_item =
        MenuItemBuilder::with_id(MENU_ID_APPROVALS, approvals_label(pending_approvals()))
            .build(app)?;
    let palette_item =
        MenuItemBuilder::with_id(MENU_ID_PALETTE, "Command Palette (Cmd+Shift+Space)")
            .build(app)?;

    // Each skin shows its trust and permissions; the active one is checked (review-3 U13).
    let mut skin_sub = SubmenuBuilder::with_id(app, "tray_switch_skin", "Switch Skin");
    let descriptors = skin_list_available_impl(state).unwrap_or_default();
    for entry in discover_available_skins(&state.overlay) {
        let id = format!("{SKIN_SWITCH_PREFIX}{}", entry.id);
        let (label, active) = match descriptors.iter().find(|d| d.id == entry.id) {
            Some(desc) => {
                let mut label = skin_menu_label(desc);
                if entry.id == DEFAULT_SKIN_ID {
                    label.push_str(" (Safe Default)");
                }
                (label, desc.active)
            }
            None => (entry.label, false),
        };
        let item = CheckMenuItemBuilder::with_id(id, label)
            .checked(active)
            .build(app)?;
        skin_sub = skin_sub.item(&item);
    }
    if let Some(notice) = skin_trust_status_impl(state)
        .ok()
        .as_ref()
        .and_then(skin_trust_notice_label)
    {
        let notice_item = MenuItemBuilder::with_id(MENU_ID_SKIN_TRUST_NOTICE, notice)
            .enabled(false)
            .build(app)?;
        skin_sub = skin_sub.separator().item(&notice_item);
    }
    let skin_submenu = skin_sub.build()?;

    let rollback_item =
        MenuItemBuilder::with_id(MENU_ID_ROLLBACK, "Emergency: Rollback Last Local Change")
            .build(app)?;

    let pause_label = if state.is_paused() {
        "Resume All Bots & Triggers"
    } else {
        "Pause All Bots & Triggers"
    };
    let pause_item = MenuItemBuilder::with_id(MENU_ID_PAUSE, pause_label).build(app)?;
    let providers_item =
        MenuItemBuilder::with_id(MENU_ID_PROVIDERS, "Providers & Sign-in…").build(app)?;
    let ssh_keys_item = MenuItemBuilder::with_id(MENU_ID_SSH_KEYS, "SSH Keys…").build(app)?;
    let access_item = MenuItemBuilder::with_id(MENU_ID_ACCESS, "Access & Security…").build(app)?;
    let audit_item = MenuItemBuilder::with_id(MENU_ID_AUDIT, "View Audit Log").build(app)?;
    let settings_item = MenuItemBuilder::with_id(MENU_ID_SETTINGS, "Settings…").build(app)?;
    let quit_item = MenuItemBuilder::with_id(
        MENU_ID_QUIT,
        quit_label(running, exit_armed(ExitKind::Quit)),
    )
    .build(app)?;

    let mut menu = MenuBuilder::new(app).item(&version_item);
    if let Some(restart_item) = &restart_item {
        menu = menu.item(restart_item);
    }
    if let Some(restart_error_item) = &restart_error_item {
        menu = menu.item(restart_error_item);
    }
    let menu = menu
        .separator()
        .item(&show_item)
        .item(&approvals_item)
        .item(&palette_item)
        .item(&providers_item)
        .item(&ssh_keys_item)
        .item(&access_item)
        .separator()
        .item(&skin_submenu)
        .item(&rollback_item)
        .separator()
        .item(&pause_item)
        .item(&audit_item)
        .item(&settings_item)
        .separator()
        .item(&quit_item)
        .build()?;

    Ok(menu)
}

/// Installs the native system tray icon and wires menu event handlers (`T6.3`).
pub fn setup_system_tray(app: &AppHandle, state: &DesktopHostState) -> Result<()> {
    let menu = build_tray_menu(app, state)?;
    let (status, approvals) = current_badge(state);

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip(tray_tooltip(
            status,
            approvals,
            pending_update(app).as_ref(),
        ))
        .on_menu_event(|app, event| {
            let id = event.id().as_ref().to_owned();
            handle_tray_menu_event(app, &id);
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    let tray = builder.build(app)?;
    let _ = tray.set_title(Some(tray_title(status, approvals)));
    Ok(())
}

/// Status and waiting approvals, as the tray shows them now.
fn current_badge(state: &DesktopHostState) -> (TrayAggregateStatus, usize) {
    let approvals = pending_approvals();
    let status = compute_tray_status(&state.world_hub.snapshot(), state.is_paused(), approvals);
    (status, approvals)
}

fn apply_badge(app: &AppHandle, status: TrayAggregateStatus, approvals: usize) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(tray_tooltip(
            status,
            approvals,
            pending_update(app).as_ref(),
        )));
        let _ = tray.set_title(Some(tray_title(status, approvals)));
    }
}

/// Updates the tray tooltip and title when the aggregate status changes. Called for World
/// Graph changes; cheap when nothing changed.
pub fn refresh_tray_status(app: &AppHandle, last: &mut Option<(TrayAggregateStatus, usize)>) {
    let Some(state) = app.try_state::<DesktopHostState>() else {
        return;
    };
    let badge = current_badge(state.inner());
    if *last == Some(badge) {
        return;
    }
    *last = Some(badge);
    apply_badge(app, badge.0, badge.1);
}

/// Rebuilds the tray menu and tooltip from current pause and live update state.
pub fn refresh_tray(app: &AppHandle) {
    let Some(state) = app.try_state::<DesktopHostState>() else {
        return;
    };
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    match build_tray_menu(app, state.inner()) {
        Ok(menu) => {
            let _ = tray.set_menu(Some(menu));
        }
        Err(err) => tracing::warn!(error = %err, "failed to rebuild tray menu"),
    }
    let (status, approvals) = current_badge(state.inner());
    apply_badge(app, status, approvals);
}

fn handle_tray_menu_event(app: &AppHandle, menu_id: &str) {
    if menu_id == MENU_ID_RESTART_UPDATE {
        request_exit(app, ExitKind::RestartToUpdate);
        return;
    }
    if menu_id == MENU_ID_QUIT {
        request_exit(app, ExitKind::Quit);
        return;
    }

    let state = app.state::<DesktopHostState>();
    if menu_id == MENU_ID_SHOW {
        if let Err(err) = show_main_window(app) {
            tracing::warn!(error = %err, "could not show the main window");
        }
        return;
    }

    if menu_id == MENU_ID_APPROVALS {
        if let Err(err) = open_or_focus_approval_window(app) {
            tracing::warn!(error = %err, "could not open the approval window");
        }
        return;
    }

    if menu_id == MENU_ID_PALETTE {
        let _ = open_or_focus_palette_window(app);
        return;
    }

    if let Some(skin_id) = menu_id.strip_prefix(SKIN_SWITCH_PREFIX) {
        if skin_activate_impl(state.inner(), skin_id).is_ok() {
            let manifest = state.resolve_skin_manifest(skin_id).ok().flatten();
            let _ = open_or_recreate_main_skin_window(
                app,
                manifest.as_ref(),
                &state.hit_test_state,
                None,
            );
        }
        // Re-check the active skin (a check item toggles itself on click).
        refresh_tray(app);
        return;
    }

    if menu_id == MENU_ID_ROLLBACK {
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let host = app_handle.state::<DesktopHostState>();
            let _ = emergency_rollback_last_local_change(host.inner()).await;
            let active_id = host.active_skin_id();
            let manifest = host.resolve_skin_manifest(&active_id).ok().flatten();
            let _ = open_or_recreate_main_skin_window(
                &app_handle,
                manifest.as_ref(),
                &host.hit_test_state,
                None,
            );
        });
        return;
    }

    if menu_id == MENU_ID_PAUSE {
        let _paused = state.toggle_paused();
        refresh_tray(app);
        return;
    }

    if menu_id == MENU_ID_PROVIDERS {
        if let Err(err) = open_or_focus_providers_window(app) {
            tracing::warn!(error = %err, "could not open the Providers & Sign-in window");
        }
        return;
    }

    if menu_id == MENU_ID_SSH_KEYS {
        if let Err(err) = open_or_focus_ssh_keys_window(app) {
            tracing::warn!(error = %err, "could not open the SSH Keys window");
        }
        return;
    }

    if menu_id == MENU_ID_ACCESS {
        if let Err(err) = open_or_focus_access_window(app) {
            tracing::warn!(error = %err, "could not open the Access & Security window");
        }
        return;
    }

    if menu_id == MENU_ID_AUDIT {
        let _ = open_or_focus_audit_window(app);
        return;
    }

    if menu_id == MENU_ID_SETTINGS {
        let _ = open_or_focus_settings_window(app);
    }
}

/// Quit or Restart to Update (review-3 U20).
///
/// While tasks run, the first click only arms the item and says what it would stop. A restart
/// first starts the relaunch helper: when that fails, nothing is stopped and the tray shows the
/// reason. Then every running session is cancelled, the drain stops the turns, and the app
/// exits only after that.
fn request_exit(app: &AppHandle, kind: ExitKind) {
    if EXIT_STARTED.load(Ordering::SeqCst) {
        return;
    }
    let state = app.state::<DesktopHostState>();
    let snapshot = state.world_hub.snapshot();
    if exit_needs_confirmation(running_background_count(&snapshot), exit_armed(kind)) {
        *EXIT_ARMED.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((kind, Instant::now() + QUIT_CONFIRM_WINDOW));
        refresh_tray(app);
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(QUIT_CONFIRM_WINDOW).await;
            refresh_tray(&app_handle);
        });
        return;
    }
    *EXIT_ARMED.lock().unwrap_or_else(|p| p.into_inner()) = None;

    if kind == ExitKind::RestartToUpdate {
        match live_update::prepare_restart(app) {
            Ok(Some(_)) => {}
            // `current` points to this build again: nothing to restart into.
            Ok(None) => return,
            Err(reason) => {
                tracing::warn!(%reason, "restart to update failed; nothing was stopped");
                refresh_tray(app);
                return;
            }
        }
    }

    if EXIT_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let sessions: Vec<SessionId> = active_sessions(&snapshot)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let host = app_handle.state::<DesktopHostState>();
        stop_sessions_for_exit(&host.scheduler, &sessions).await;
        app_handle.exit(0);
    });
}

/// How the cancellation of running sessions ended before an exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitStopReport {
    /// Sessions whose cancellation finished.
    pub cancelled: usize,
    /// Sessions whose cancellation returned an error or did not finish.
    pub failed: usize,
    /// `true` when the cancellations did not all finish within the cancel timeout.
    pub timed_out: bool,
}

/// Stops `sessions` so they are recorded as cancelled, not interrupted, then drains the
/// scheduler and kills every agent process group that is still alive.
///
/// The cancellations get [`QUIT_CANCEL_TIMEOUT`]. When they need longer, they are not dropped:
/// they keep running alongside the drain (bounded by [`QUIT_DRAIN_TIMEOUT`]), and the timeout is
/// logged with the sessions it concerns.
pub async fn stop_sessions_for_exit(
    scheduler: &bs_core::SessionScheduler,
    sessions: &[SessionId],
) -> ExitStopReport {
    stop_sessions_with_timeouts(scheduler, sessions, QUIT_CANCEL_TIMEOUT, QUIT_DRAIN_TIMEOUT).await
}

/// [`stop_sessions_for_exit`] with explicit timeouts.
pub async fn stop_sessions_with_timeouts(
    scheduler: &bs_core::SessionScheduler,
    sessions: &[SessionId],
    cancel_timeout: Duration,
    drain_timeout: Duration,
) -> ExitStopReport {
    fn count<E>(results: &[std::result::Result<(), E>]) -> (usize, usize) {
        let failed = results.iter().filter(|r| r.is_err()).count();
        (results.len() - failed, failed)
    }
    let mut cancels = Box::pin(futures_util::future::join_all(
        sessions.iter().map(|id| scheduler.cancel_session(id)),
    ));
    let report = match tokio::time::timeout(cancel_timeout, &mut cancels).await {
        Ok(results) => {
            let (cancelled, failed) = count(&results);
            bs_runtime::shutdown_agents(scheduler, drain_timeout).await;
            ExitStopReport {
                cancelled,
                failed,
                timed_out: false,
            }
        }
        Err(_) => {
            tracing::warn!(
                sessions = sessions.len(),
                "sessions did not finish cancelling in time; they keep going while the drain runs"
            );
            let drain = bs_runtime::shutdown_agents(scheduler, drain_timeout);
            tokio::pin!(drain);
            tokio::select! {
                results = &mut cancels => {
                    drain.await;
                    let (cancelled, failed) = count(&results);
                    ExitStopReport { cancelled, failed, timed_out: true }
                }
                () = &mut drain => ExitStopReport {
                    cancelled: 0,
                    failed: sessions.len(),
                    timed_out: true,
                },
            }
        }
    };
    if report.failed > 0 {
        tracing::warn!(
            failed = report.failed,
            timed_out = report.timed_out,
            "some sessions could not be recorded as cancelled before the exit"
        );
    }
    tracing::info!(
        cancelled = report.cancelled,
        failed = report.failed,
        timed_out = report.timed_out,
        "sessions stopped for exit"
    );
    report
}

fn open_or_focus_audit_window(app: &AppHandle) -> Result<()> {
    if let Some(existing) = app.get_webview_window(TRUSTED_WINDOW_AUDIT) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url: tauri::Url = "skin://core-trusted/audit.html"
        .parse()
        .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))?;

    WebviewWindowBuilder::new(app, TRUSTED_WINDOW_AUDIT, WebviewUrl::External(url))
        .title("Bot Swarm — Audit Log")
        .inner_size(800.0, 560.0)
        .center()
        .build()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn quit_label_names_the_running_tasks_only_when_armed() {
        assert_eq!(quit_label(0, true), "Quit Bot Swarm");
        assert_eq!(quit_label(2, false), "Quit Bot Swarm");
        assert_eq!(
            quit_label(1, true),
            "Quit Bot Swarm — click again to stop 1 running task"
        );
        assert_eq!(
            quit_label(3, true),
            "Quit Bot Swarm — click again to stop 3 running tasks"
        );
        assert_eq!(tray_title_for_status(TrayAggregateStatus::Idle), "");
        assert_eq!(
            tray_title_for_status(TrayAggregateStatus::NeedsAttention),
            "!"
        );
    }

    fn session(state: SessionState) -> bs_proto::WorldSession {
        bs_proto::WorldSession {
            id: SessionId::new_ulid(),
            kind: SessionKind::Task,
            node_id: bs_proto::NodeId::new("node_a"),
            project_id: None,
            bot_id: None,
            origin_session_id: None,
            title: "t".to_owned(),
            state,
            activity: bs_proto::ActivityKind::Idle,
            worktree_branch: None,
            progress: None,
            complexity: None,
            dag_steps: Vec::new(),
            token_usage: None,
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    fn snapshot_with(states: &[SessionState]) -> WorldSnapshot {
        WorldSnapshot {
            sessions: states.iter().map(|s| session(*s)).collect(),
            ..WorldSnapshot::default()
        }
    }

    #[test]
    fn tray_status_follows_sessions_and_approvals() {
        use TrayAggregateStatus::{Idle, NeedsAttention, Paused, Working};
        assert_eq!(compute_tray_status(&snapshot_with(&[]), false, 0), Idle);
        // Finished sessions are history, not work.
        let done = [
            SessionState::Completed,
            SessionState::Failed,
            SessionState::Cancelled,
        ];
        assert_eq!(compute_tray_status(&snapshot_with(&done), false, 0), Idle);
        for running in [
            SessionState::Queued,
            SessionState::Thinking,
            SessionState::Acting,
        ] {
            assert_eq!(
                compute_tray_status(&snapshot_with(&[running]), false, 0),
                Working
            );
        }
        let waiting = snapshot_with(&[SessionState::Acting, SessionState::WaitingInput]);
        assert_eq!(compute_tray_status(&waiting, false, 0), NeedsAttention);
        // A waiting approval needs attention even when nothing runs.
        assert_eq!(
            compute_tray_status(&snapshot_with(&[]), false, 1),
            NeedsAttention
        );
        assert_eq!(compute_tray_status(&waiting, true, 3), Paused);
    }

    #[test]
    fn tray_title_carries_the_approval_badge() {
        assert_eq!(tray_title(TrayAggregateStatus::Idle, 0), "");
        assert_eq!(tray_title(TrayAggregateStatus::Working, 0), "…");
        assert_eq!(tray_title(TrayAggregateStatus::NeedsAttention, 2), "! 2");
        assert_eq!(tray_title(TrayAggregateStatus::Paused, 1), "‖ 1");
    }

    #[test]
    fn approvals_label_shows_the_waiting_count() {
        assert_eq!(approvals_label(0), "Approvals…");
        assert_eq!(approvals_label(3), "Approvals (3 waiting)…");
    }

    #[test]
    fn tooltip_and_label_mention_pending_build() {
        let update = PendingUpdate {
            build_id: "0.1.0+abc1234-20261201T175100Z".to_owned(),
            app_path: PathBuf::from("/x/Bot Swarm.app"),
        };
        assert_eq!(
            tray_tooltip(TrayAggregateStatus::Idle, 0, None),
            "Bot Swarm — Idle"
        );
        assert_eq!(
            tray_tooltip(TrayAggregateStatus::Working, 0, Some(&update)),
            "Bot Swarm — Working — Update ready: 0.1.0+abc1234, 2026-12-01 17:51 UTC"
        );
        assert_eq!(
            tray_tooltip(TrayAggregateStatus::NeedsAttention, 2, None),
            "Bot Swarm — Needs Attention — 2 approvals waiting"
        );
        assert_eq!(
            restart_to_update_label(&update, 0, false),
            "Restart to Update (0.1.0+abc1234, 2026-12-01 17:51 UTC)"
        );
        // Restart asks before it stops running tasks, like Quit (review-3 U20).
        assert_eq!(
            restart_to_update_label(&update, 2, true),
            "Restart to Update (0.1.0+abc1234, 2026-12-01 17:51 UTC) — click again to stop 2 running tasks"
        );
        assert!(exit_needs_confirmation(1, false));
        assert!(!exit_needs_confirmation(1, true));
        assert!(!exit_needs_confirmation(0, false));
    }
}
