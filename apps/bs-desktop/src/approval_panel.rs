//! The trusted approval panel: Core's approval page, shown inside the main window, in a place
//! that the skin reserves (`SEC-S3`).
//!
//! A skin is package code and shows Bot output, so it must never approve anything. The panel
//! is therefore its own window with its own WebView (`core-approval`): the skin cannot read it,
//! change it or click in it. The window has no frame and is a child of the main window, so it
//! moves with it and stays inside it. To the user it is a part of the chat.
//!
//! The skin only says where: it reserves a slot (an empty box) and reports the slot's place and
//! what the user looks at there ([`SlotSubject`]). Core decides what the panel shows: the
//! approvals that belong to that subject ([`PendingApproval::belongs_to`]). The page reads
//! every item from Core by itself. Nothing that the skin sends is shown.
//!
//! No slot, no panel: an approval waits until the user opens the context it belongs to
//! (`docs/ux-rules.md`). No other window opens for it.
//!
//! A skin can hide the panel, move it inside the main window, or draw a false one. It cannot
//! make the panel approve. The page also ignores clicks for a short time after the panel
//! moved, so a skin cannot move a button under the pointer.

use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::approval_inbox::{PendingApproval, SlotSubject};
use crate::error::{DesktopError, Result};
use crate::ipc_commands::{ensure_trusted_approval_caller, MAIN_SKIN_WINDOW_LABEL};
use crate::state::DesktopHostState;
use crate::trusted_ui::TRUSTED_WINDOW_APPROVAL;

/// Event for the skin: what waits, and how high the open slot must be.
pub const EVENT_APPROVALS: &str = "bs://approvals";
/// Event for the panel page: the waiting items, the subject or the place changed.
pub const EVENT_APPROVAL_PANEL: &str = "bs://approval-panel";

/// The panel is not shown in a slot smaller than this (logical pixels).
const MIN_WIDTH: f64 = 280.0;
const MIN_HEIGHT: f64 = 40.0;
/// Slot height before the page has measured its content.
const DEFAULT_HEIGHT: f64 = 96.0;
/// The largest part of the main window's height that the slot may take.
const MAX_HEIGHT_SHARE: f64 = 0.7;
/// A skin has a few views with a slot at a time (a chat, a drawer over it). More is an error
/// in the skin: the oldest slot goes.
const MAX_SLOTS: usize = 8;

/// A rectangle in the main window: logical pixels from the top-left corner of its content.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SlotRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The slot that a skin reserved.
#[derive(Debug, Clone, PartialEq)]
struct Slot {
    id: String,
    subject: SlotSubject,
    /// `None` while the skin shows something over the slot, or before it measured it.
    rect: Option<SlotRect>,
}

/// What the skin gets: the waiting items (kind and owner only) and the height for the open slot.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ApprovalsState {
    pub waiting: Vec<PendingApproval>,
    pub slot: Option<SlotHeight>,
}

/// The open slot and the height it must have. Every other slot has no height.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlotHeight {
    pub slot_id: String,
    pub height: f64,
}

/// What the panel page gets: where it is shown, and the keys of the items to show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ApprovalPanelView {
    /// The context in words, for example `Bot Builder · Project Workspace`.
    pub context: String,
    pub keys: Vec<String>,
    /// A decision runs, or its result is still on the page: the page keeps its cards.
    pub busy: bool,
}

/// What the panel page shows: the subject of the open slot, the keys of its items, and
/// whether a decision runs there.
type PageState = (Option<SlotSubject>, Vec<String>, bool);

#[derive(Debug, Default)]
struct Inner {
    /// The slots that the skin reserved, oldest first.
    slots: Vec<Slot>,
    pending: Vec<PendingApproval>,
    /// Height of the page's content, as the page measured it. `0.0` before that.
    content_height: f64,
    /// The slot in which the page runs a decision or still shows its result. The panel stays
    /// in that slot although the item no longer waits, so the user sees how it ended.
    busy_slot: Option<String>,
    /// Where the panel window is now. `None` when it is hidden.
    placed: Option<SlotRect>,
    /// The last state sent to the skin.
    sent: Option<ApprovalsState>,
    /// The last state the page was told about.
    page: Option<PageState>,
}

/// State of the approval panel. Managed by Tauri.
#[derive(Debug, Default)]
pub struct ApprovalPanelState {
    inner: Mutex<Inner>,
}

impl Inner {
    /// Reserves or moves a slot. `true` when something changed.
    fn set_slot(&mut self, slot: Slot) -> bool {
        if let Some(known) = self.slots.iter_mut().find(|known| known.id == slot.id) {
            let changed = *known != slot;
            *known = slot;
            return changed;
        }
        if self.slots.len() >= MAX_SLOTS {
            self.slots.remove(0);
        }
        self.slots.push(slot);
        true
    }

    /// Gives a slot back. `true` when it was reserved.
    fn remove_slot(&mut self, slot_id: &str) -> bool {
        let before = self.slots.len();
        self.slots.retain(|slot| slot.id != slot_id);
        if self.busy_slot.as_deref() == Some(slot_id) {
            self.busy_slot = None;
        }
        self.slots.len() != before
    }

    fn keys_of(&self, slot: &Slot) -> Vec<String> {
        self.pending
            .iter()
            .filter(|item| item.belongs_to(&slot.subject))
            .map(|item| item.key.clone())
            .collect()
    }

    fn is_busy(&self, slot: &Slot) -> bool {
        self.busy_slot.as_ref() == Some(&slot.id)
    }

    /// The slot that the panel belongs in: the newest one with something to show. A view that
    /// the skin opened later (a drawer) is in front of an older one (the chat under it).
    fn open_slot(&self) -> Option<&Slot> {
        self.slots.iter().rev().find(|slot| {
            self.is_busy(slot)
                || self
                    .pending
                    .iter()
                    .any(|item| item.belongs_to(&slot.subject))
        })
    }

    fn skin_state(&self, main_height: f64) -> ApprovalsState {
        ApprovalsState {
            waiting: self.pending.clone(),
            slot: self.open_slot().map(|slot| SlotHeight {
                slot_id: slot.id.clone(),
                height: slot_height(self.content_height, main_height),
            }),
        }
    }

    fn page_state(&self) -> PageState {
        self.open_slot().map_or_else(PageState::default, |slot| {
            (
                Some(slot.subject.clone()),
                self.keys_of(slot),
                self.is_busy(slot),
            )
        })
    }

    /// Where the panel must be now. `None` hides it: no slot has something to show, or the
    /// skin shows something over the slot.
    fn placement(&self, main_width: f64, main_height: f64) -> Option<SlotRect> {
        clamp_to_window(self.open_slot()?.rect?, main_width, main_height)
    }
}

/// The height the slot gets for content of `content_height`, in a main window of `main_height`.
pub fn slot_height(content_height: f64, main_height: f64) -> f64 {
    let wanted = if content_height > 0.0 {
        content_height
    } else {
        DEFAULT_HEIGHT
    };
    let max = (main_height * MAX_HEIGHT_SHARE).max(MIN_HEIGHT);
    wanted.clamp(MIN_HEIGHT, max).ceil()
}

/// The part of `rect` inside a main window of the given size. `None` when the rest is too
/// small for the panel, or when a number is not finite.
pub fn clamp_to_window(rect: SlotRect, main_width: f64, main_height: f64) -> Option<SlotRect> {
    let all = [rect.x, rect.y, rect.width, rect.height];
    if all.iter().any(|n| !n.is_finite()) {
        return None;
    }
    let x = rect.x.max(0.0);
    let y = rect.y.max(0.0);
    let width = (rect.x + rect.width).min(main_width) - x;
    let height = (rect.y + rect.height).min(main_height) - y;
    (width >= MIN_WIDTH && height >= MIN_HEIGHT).then_some(SlotRect {
        x: x.round(),
        y: y.round(),
        width: width.round(),
        height: height.round(),
    })
}

/// The context of `subject` in words. The names come from Core, not from the skin.
fn context_label(state: &DesktopHostState, subject: &SlotSubject) -> String {
    let world = state.world_hub.snapshot();
    let mut parts = Vec::new();
    if let Some(bot_id) = &subject.bot_id {
        let name = world
            .bots
            .iter()
            .find(|bot| bot.id.as_str() == bot_id)
            .map_or(bot_id.as_str(), |bot| bot.name.as_str());
        parts.push(format!("Bot {name}"));
    }
    if let Some(project_id) = &subject.project_id {
        let name = world
            .projects
            .iter()
            .find(|project| project.id.as_str() == project_id)
            .map_or(project_id.as_str(), |project| project.name.as_str());
        parts.push(format!("Project {name}"));
    }
    if subject.packages {
        parts.push("Packages".to_owned());
    }
    parts.join(" · ")
}

/// Runs `f` on the panel state. `None` before the state is managed.
fn with_inner<T>(app: &AppHandle, f: impl FnOnce(&mut Inner) -> T) -> Option<T> {
    let state = app.try_state::<ApprovalPanelState>()?;
    let mut inner = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
    Some(f(&mut inner))
}

/// Logical size of the main window's content, when the window is on screen.
fn main_window_size(app: &AppHandle) -> Option<(WebviewWindow, f64, f64)> {
    let main = app.get_webview_window(MAIN_SKIN_WINDOW_LABEL)?;
    if !main.is_visible().unwrap_or(false) {
        return None;
    }
    let scale = main.scale_factor().ok()?;
    let size = main.inner_size().ok()?.to_logical::<f64>(scale);
    Some((main, size.width, size.height))
}

/// Brings the skin, the panel window and the panel page in line with the state. It does
/// nothing when they are in line already.
fn sync(app: &AppHandle) {
    let main = main_window_size(app);
    let (main_width, main_height) = main.as_ref().map_or((0.0, 0.0), |(_, w, h)| (*w, *h));
    let Some((to_skin, placement, moved, to_page)) = with_inner(app, |inner| {
        let skin = inner.skin_state(main_height);
        let to_skin = (inner.sent.as_ref() != Some(&skin)).then(|| {
            inner.sent = Some(skin.clone());
            skin
        });
        let placement = inner.placement(main_width, main_height);
        let moved = inner.placed != placement;
        inner.placed = placement;
        let page = inner.page_state();
        let to_page = moved || inner.page.as_ref() != Some(&page);
        inner.page = Some(page);
        (to_skin, placement, moved, to_page)
    }) else {
        return;
    };
    if let Some(state) = to_skin {
        let _ = app.emit_to(MAIN_SKIN_WINDOW_LABEL, EVENT_APPROVALS, &state);
    }
    if moved {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || place_window(&handle, placement));
    }
    if to_page {
        let _ = app.emit_to(
            TRUSTED_WINDOW_APPROVAL,
            EVENT_APPROVAL_PANEL,
            serde_json::json!({ "moved": moved }),
        );
    }
}

/// Takes the items that wait now (from the inbox watcher). The watcher calls this at a fixed
/// interval, so the panel also follows a main window that was hidden and is shown again.
pub fn set_pending(app: &AppHandle, pending: Vec<PendingApproval>) {
    with_inner(app, |inner| inner.pending = pending);
    sync(app);
}

/// Forgets every slot: the skin was loaded again, or the main window went away.
pub fn clear_slots(app: &AppHandle) {
    with_inner(app, |inner| {
        inner.slots.clear();
        inner.busy_slot = None;
    });
    sync(app);
}

/// Puts the panel where it belongs again after the main window moved or changed its size.
pub fn main_window_changed(app: &AppHandle) {
    // Forget the place, so `sync` places the window again.
    with_inner(app, |inner| inner.placed = None);
    sync(app);
}

/// The main window was hidden, or is on screen again: the panel goes with it.
pub fn main_window_shown_or_hidden(app: &AppHandle) {
    sync(app);
}

fn build_window(app: &AppHandle, main: &WebviewWindow) -> Result<WebviewWindow> {
    let url: tauri::Url = "core-approval://localhost/index.html"
        .parse()
        .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))?;
    let builder =
        WebviewWindowBuilder::new(app, TRUSTED_WINDOW_APPROVAL, WebviewUrl::External(url))
            .title("Bot Swarm approvals")
            .decorations(false)
            .shadow(false)
            .resizable(false)
            .skip_taskbar(true)
            .focused(false)
            .visible(false)
            .always_on_top(main.is_always_on_top().unwrap_or(false));
    // On macOS the window becomes a child when it is shown (`attach`).
    #[cfg(not(target_os = "macos"))]
    let builder = builder.parent(main)?;
    Ok(builder.build()?)
}

/// Shows the panel window at `placement` in the main window, or hides it. Main thread only.
fn place_window(app: &AppHandle, placement: Option<SlotRect>) {
    let panel = app.get_webview_window(TRUSTED_WINDOW_APPROVAL);
    let main = app.get_webview_window(MAIN_SKIN_WINDOW_LABEL);
    let (Some(rect), Some(main)) = (placement, main) else {
        if let Some(panel) = panel {
            tracing::debug!("approval panel hidden");
            hide(&panel);
        }
        return;
    };
    let panel = match panel {
        Some(panel) => panel,
        None => match build_window(app, &main) {
            Ok(panel) => panel,
            Err(err) => {
                tracing::warn!(error = %err, "could not create the approval panel");
                return;
            }
        },
    };
    let (Ok(origin), Ok(scale)) = (main.inner_position(), main.scale_factor()) else {
        return;
    };
    let _ = panel.set_size(tauri::LogicalSize::new(rect.width, rect.height));
    let _ = panel.set_position(tauri::PhysicalPosition::new(
        f64::from(origin.x) + rect.x * scale,
        f64::from(origin.y) + rect.y * scale,
    ));
    show(&main, &panel);
    tracing::debug!(?rect, "approval panel shown");
}

/// Shows the panel as a child of the main window. It does not take the keyboard focus.
#[cfg(target_os = "macos")]
fn show(main: &WebviewWindow, panel: &WebviewWindow) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    let (Ok(parent), Ok(child)) = (main.ns_window(), panel.ns_window()) else {
        return;
    };
    let (parent, child) = (parent.cast::<AnyObject>(), child.cast::<AnyObject>());
    // SAFETY: both pointers are live `NSWindow`s of this app, and this is the main thread
    // (`place_window`). `1` is `NSWindowAbove`.
    unsafe {
        let has_parent: *mut AnyObject = msg_send![child, parentWindow];
        if has_parent.is_null() {
            let _: () = msg_send![parent, addChildWindow: child, ordered: 1isize];
        }
    }
}

#[cfg(target_os = "macos")]
fn hide(panel: &WebviewWindow) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    let Ok(child) = panel.ns_window() else {
        return;
    };
    let child = child.cast::<AnyObject>();
    // SAFETY: as in `show`. A child window must leave its parent before it is ordered out, or
    // AppKit shows it again with the parent.
    unsafe {
        let parent: *mut AnyObject = msg_send![child, parentWindow];
        if !parent.is_null() {
            let _: () = msg_send![parent, removeChildWindow: child];
        }
        let _: () = msg_send![child, orderOut: std::ptr::null_mut::<AnyObject>()];
    }
}

#[cfg(not(target_os = "macos"))]
fn show(_main: &WebviewWindow, panel: &WebviewWindow) {
    let _ = panel.show();
}

#[cfg(not(target_os = "macos"))]
fn hide(panel: &WebviewWindow) {
    let _ = panel.hide();
}

fn ensure_main_skin_caller(window: &WebviewWindow) -> Result<()> {
    if window.label() == MAIN_SKIN_WINDOW_LABEL {
        Ok(())
    } else {
        Err(DesktopError::UntrustedWindowCaller {
            label: window.label().to_owned(),
        })
    }
}

/// The skin reserves or moves an approval slot. `rect` is `None` while the skin shows
/// something over the slot.
#[tauri::command(rename_all = "snake_case")]
pub async fn approval_slot_set(
    app: AppHandle,
    window: WebviewWindow,
    slot_id: String,
    subject: SlotSubject,
    rect: Option<SlotRect>,
) -> Result<()> {
    ensure_main_skin_caller(&window)?;
    let slot = Slot {
        id: slot_id,
        subject,
        rect,
    };
    if with_inner(&app, |inner| inner.set_slot(slot)) == Some(true) {
        sync(&app);
    }
    Ok(())
}

/// The skin gives a slot back.
#[tauri::command(rename_all = "snake_case")]
pub async fn approval_slot_clear(
    app: AppHandle,
    window: WebviewWindow,
    slot_id: String,
) -> Result<()> {
    ensure_main_skin_caller(&window)?;
    if with_inner(&app, |inner| inner.remove_slot(&slot_id)) == Some(true) {
        sync(&app);
    }
    Ok(())
}

/// What waits (kind and owner only), and the height for the open slot. For the skin's badges.
#[tauri::command(rename_all = "snake_case")]
pub async fn approvals_state(app: AppHandle, window: WebviewWindow) -> Result<ApprovalsState> {
    ensure_main_skin_caller(&window)?;
    let main_height = main_window_size(&app).map_or(0.0, |(_, _, height)| height);
    Ok(with_inner(&app, |inner| inner.skin_state(main_height)).unwrap_or_default())
}

/// What the panel shows now. Trusted approval panel only.
#[tauri::command(rename_all = "snake_case")]
pub async fn approval_panel_view(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<ApprovalPanelView> {
    ensure_trusted_approval_caller(window.label())?;
    let (subject, keys, busy) = with_inner(&app, |inner| inner.page_state()).unwrap_or_default();
    Ok(ApprovalPanelView {
        context: subject.map_or_else(String::new, |s| context_label(state.inner(), &s)),
        keys,
        busy,
    })
}

/// The panel page starts a decision (`busy`), or is done with its result. While it is busy,
/// the panel stays in its slot. Trusted approval panel only.
#[tauri::command(rename_all = "snake_case")]
pub async fn approval_panel_set_busy(
    app: AppHandle,
    window: WebviewWindow,
    busy: bool,
) -> Result<()> {
    ensure_trusted_approval_caller(window.label())?;
    with_inner(&app, |inner| {
        inner.busy_slot = if busy {
            inner.open_slot().map(|slot| slot.id.clone())
        } else {
            None
        };
    });
    sync(&app);
    Ok(())
}

/// The panel page reports the height of its content. Trusted approval panel only.
#[tauri::command(rename_all = "snake_case")]
pub async fn approval_panel_set_height(
    app: AppHandle,
    window: WebviewWindow,
    height: f64,
) -> Result<()> {
    ensure_trusted_approval_caller(window.label())?;
    if !height.is_finite() || height < 0.0 {
        return Err(DesktopError::InvalidArgument(
            "The height is not a number.".to_owned(),
        ));
    }
    let changed = with_inner(&app, |inner| {
        let changed = (inner.content_height - height).abs() >= 1.0;
        if changed {
            inner.content_height = height;
        }
        changed
    });
    if changed == Some(true) {
        sync(&app);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> SlotRect {
        SlotRect {
            x,
            y,
            width,
            height,
        }
    }

    fn pending(key: &str, bot: Option<&str>) -> PendingApproval {
        PendingApproval {
            key: key.to_owned(),
            kind: "package",
            bot_id: bot.map(str::to_owned),
            project_id: None,
        }
    }

    fn chat_slot(id: &str, bot: &str, rect: Option<SlotRect>) -> Slot {
        Slot {
            id: id.to_owned(),
            subject: SlotSubject {
                bot_id: Some(bot.to_owned()),
                ..SlotSubject::default()
            },
            rect,
        }
    }

    #[test]
    fn the_slot_height_follows_the_content_within_limits() {
        assert_eq!(slot_height(0.0, 800.0), DEFAULT_HEIGHT);
        assert_eq!(slot_height(200.4, 800.0), 201.0);
        assert_eq!(slot_height(5.0, 800.0), MIN_HEIGHT);
        assert_eq!(slot_height(5000.0, 800.0), 560.0);
        // A very small main window still gets the minimum.
        assert_eq!(slot_height(300.0, 10.0), MIN_HEIGHT);
    }

    #[test]
    fn the_panel_stays_inside_the_main_window() {
        assert_eq!(
            clamp_to_window(rect(10.0, 20.0, 400.0, 100.0), 1000.0, 800.0),
            Some(rect(10.0, 20.0, 400.0, 100.0))
        );
        // Over the right and bottom edges: cut.
        assert_eq!(
            clamp_to_window(rect(700.0, 750.0, 400.0, 100.0), 1000.0, 800.0),
            Some(rect(700.0, 750.0, 300.0, 50.0))
        );
        // Off the left edge: cut, and then too narrow.
        assert_eq!(
            clamp_to_window(rect(-300.0, 0.0, 400.0, 100.0), 1000.0, 800.0),
            None
        );
        // Outside the window, too small, or not a number.
        assert_eq!(
            clamp_to_window(rect(2000.0, 0.0, 400.0, 100.0), 1000.0, 800.0),
            None
        );
        assert_eq!(
            clamp_to_window(rect(0.0, 0.0, 400.0, 10.0), 1000.0, 800.0),
            None
        );
        assert_eq!(
            clamp_to_window(rect(f64::NAN, 0.0, 400.0, 100.0), 1000.0, 800.0),
            None
        );
    }

    #[test]
    fn the_panel_shows_only_what_belongs_to_the_open_slot() {
        let mut inner = Inner {
            pending: vec![pending("a", Some("b1")), pending("b", Some("b2"))],
            ..Inner::default()
        };
        // No slot: nothing is placed, and the skin still learns that items wait.
        assert_eq!(inner.placement(1000.0, 800.0), None);
        assert_eq!(inner.skin_state(800.0).waiting.len(), 2);
        assert_eq!(inner.skin_state(800.0).slot, None);
        assert_eq!(inner.page_state(), PageState::default());

        let place = rect(0.0, 500.0, 600.0, 96.0);
        assert!(inner.set_slot(chat_slot("s1", "b1", Some(place))));
        assert!(!inner.set_slot(chat_slot("s1", "b1", Some(place))));
        assert_eq!(inner.page_state().1, ["a"]);
        assert_eq!(inner.placement(1000.0, 800.0), Some(place));
        let height = Some(SlotHeight {
            slot_id: "s1".to_owned(),
            height: DEFAULT_HEIGHT,
        });
        assert_eq!(inner.skin_state(800.0).slot, height);

        // The skin shows something over the slot: hidden, and the slot keeps its height.
        assert!(inner.set_slot(chat_slot("s1", "b1", None)));
        assert_eq!(inner.placement(1000.0, 800.0), None);
        assert_eq!(inner.skin_state(800.0).slot, height);

        // The chat of a Bot with nothing waiting: no panel, and no slot has a height.
        assert!(inner.remove_slot("s1"));
        inner.set_slot(chat_slot("s2", "b3", Some(place)));
        assert_eq!(inner.placement(1000.0, 800.0), None);
        assert_eq!(inner.skin_state(800.0).slot, None);
        assert_eq!(inner.page_state(), PageState::default());
    }

    #[test]
    fn the_newest_slot_with_something_to_show_gets_the_panel() {
        let chat = rect(300.0, 500.0, 600.0, 96.0);
        let drawer = rect(0.0, 60.0, 400.0, 96.0);
        let mut inner = Inner {
            pending: vec![pending("a", Some("b1"))],
            ..Inner::default()
        };
        inner.set_slot(chat_slot("chat", "b1", Some(chat)));
        // A drawer with the Packages view opens beside the chat. Nothing waits there.
        inner.set_slot(Slot {
            id: "packages".to_owned(),
            subject: SlotSubject {
                packages: true,
                ..SlotSubject::default()
            },
            rect: Some(drawer),
        });
        assert_eq!(inner.placement(1000.0, 800.0), Some(chat));

        // Now an item waits in the Packages view: the drawer is in front, so it shows there.
        inner.pending.push(pending("p", None));
        assert_eq!(inner.placement(1000.0, 800.0), Some(drawer));
        assert_eq!(inner.page_state().1, ["p"]);
        assert_eq!(
            inner.skin_state(800.0).slot.map(|slot| slot.slot_id),
            Some("packages".to_owned())
        );

        // The drawer closes: the chat has the panel again, with no new report from the skin.
        inner.remove_slot("packages");
        assert_eq!(inner.placement(1000.0, 800.0), Some(chat));
        assert_eq!(inner.page_state().1, ["a"]);
    }

    #[test]
    fn a_skin_cannot_reserve_slots_without_end() {
        let mut inner = Inner::default();
        for n in 0..50 {
            inner.set_slot(chat_slot(&format!("s{n}"), "b1", None));
        }
        assert_eq!(inner.slots.len(), MAX_SLOTS);
        assert_eq!(inner.slots.last().map(|slot| slot.id.as_str()), Some("s49"));
    }

    #[test]
    fn the_panel_stays_in_its_slot_while_a_decision_runs() {
        let place = rect(0.0, 500.0, 600.0, 96.0);
        let mut inner = Inner {
            pending: vec![pending("a", Some("b1"))],
            busy_slot: Some("s1".to_owned()),
            ..Inner::default()
        };
        inner.set_slot(chat_slot("s1", "b1", Some(place)));
        // The user approved: the item no longer waits, and the page shows how it ends.
        inner.pending.clear();
        assert_eq!(
            inner.page_state(),
            (inner.slots[0].subject.clone().into(), vec![], true)
        );
        assert_eq!(inner.placement(1000.0, 800.0), Some(place));
        // The user opens another chat: the slot goes, and nothing is busy any more.
        inner.remove_slot("s1");
        inner.set_slot(chat_slot("s2", "b2", Some(place)));
        assert_eq!(inner.busy_slot, None);
        assert_eq!(inner.placement(1000.0, 800.0), None);
    }
}
