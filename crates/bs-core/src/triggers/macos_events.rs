//! macOS OS events for `environment` triggers (`T4.2`): screen lock and unlock, and the power
//! source (AC or battery).
//!
//! A dedicated thread runs a CoreFoundation run loop with an IOKit power source watch, and
//! registers for the distributed notifications `com.apple.screenIsLocked` /
//! `com.apple.screenIsUnlocked`. Each arrives as an [`EnvEvent`].
//!
//! macOS delivers distributed notifications only through the **main** thread's run loop,
//! whatever thread registered (verified 2026-12-02). The desktop app runs that loop (AppKit),
//! so it gets screen events. The headless daemon does not (Tokio owns its main thread), so on a
//! headless Mac only the power events arrive. Power events use the monitor thread's own run
//! loop and work in both.
//!
//! System wake is detected by the trigger host from a wall-clock jump, so this module does not
//! register for sleep notifications (they need an acknowledgement, and a missed one delays the
//! Mac's sleep).

use crate::triggers::env_hooks::EnvEvent;
use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_foundation_sys::base::CFTypeRef;
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::notification_center::{
    CFNotificationCenterAddObserver, CFNotificationCenterGetDistributedCenter,
    CFNotificationCenterRef, CFNotificationName,
    CFNotificationSuspensionBehaviorDeliverImmediately,
};
use core_foundation_sys::runloop::{
    kCFRunLoopDefaultMode, CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRun,
    CFRunLoopSourceRef,
};
use core_foundation_sys::string::CFStringRef;
use std::ffi::c_void;
use std::sync::Mutex;
use tokio::sync::mpsc::UnboundedSender;

/// Distributed notification sent when the screen locks.
pub const SCREEN_LOCKED_NOTIFICATION: &str = "com.apple.screenIsLocked";
/// Distributed notification sent when the screen unlocks.
pub const SCREEN_UNLOCKED_NOTIFICATION: &str = "com.apple.screenIsUnlocked";

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPSNotificationCreateRunLoopSource(
        callback: extern "C" fn(*mut c_void),
        context: *mut c_void,
    ) -> CFRunLoopSourceRef;
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSGetProvidingPowerSourceType(snapshot: CFTypeRef) -> CFStringRef;
}

/// The state shared with the C callbacks. It lives as long as the thread (forever).
struct MonitorContext {
    tx: UnboundedSender<EnvEvent>,
    /// `(notification name, event)` pairs this monitor listens to.
    names: Vec<(String, EnvEvent)>,
    /// Last power source seen, so only a change is sent.
    power: Mutex<Option<EnvEvent>>,
}

/// Maps the power source type of IOKit (`"AC Power"`, `"Battery Power"`) to an event.
pub fn power_event_for_source(source: &str) -> Option<EnvEvent> {
    match source {
        "AC Power" => Some(EnvEvent::PowerAcConnected),
        "Battery Power" => Some(EnvEvent::PowerOnBattery),
        _ => None,
    }
}

/// Maps a distributed notification name to an event.
pub fn screen_event_for_notification(name: &str) -> Option<EnvEvent> {
    match name {
        SCREEN_LOCKED_NOTIFICATION => Some(EnvEvent::ScreenLocked),
        SCREEN_UNLOCKED_NOTIFICATION => Some(EnvEvent::ScreenUnlocked),
        _ => None,
    }
}

extern "C" fn on_notification(
    _center: CFNotificationCenterRef,
    observer: *mut c_void,
    name: CFNotificationName,
    _object: *const c_void,
    _user_info: CFDictionaryRef,
) {
    if observer.is_null() || name.is_null() {
        return;
    }
    // SAFETY: `observer` is the leaked `MonitorContext` registered below; it is never freed.
    let ctx = unsafe { &*(observer as *const MonitorContext) };
    // SAFETY: `name` is a valid CFString for the duration of the callback.
    let name = unsafe { CFString::wrap_under_get_rule(name) }.to_string();
    if let Some((_, event)) = ctx.names.iter().find(|(n, _)| *n == name) {
        let _ = ctx.tx.send(event.clone());
    }
}

/// The current power source, as an event.
pub fn current_power_event() -> Option<EnvEvent> {
    // SAFETY: plain IOKit calls; the snapshot is a +1 reference released by the wrapper, and
    // the returned type string follows the get rule.
    unsafe {
        let snapshot = IOPSCopyPowerSourcesInfo();
        if snapshot.is_null() {
            return None;
        }
        let snapshot = core_foundation::base::CFType::wrap_under_create_rule(snapshot);
        let source = IOPSGetProvidingPowerSourceType(snapshot.as_CFTypeRef());
        if source.is_null() {
            return None;
        }
        power_event_for_source(&CFString::wrap_under_get_rule(source).to_string())
    }
}

extern "C" fn on_power_change(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` is the leaked `MonitorContext` registered below; it is never freed.
    let ctx = unsafe { &*(context as *const MonitorContext) };
    let Some(event) = current_power_event() else {
        return;
    };
    let mut last = ctx.power.lock().unwrap_or_else(|p| p.into_inner());
    if last.as_ref() != Some(&event) {
        *last = Some(event.clone());
        let _ = ctx.tx.send(event);
    }
}

/// Starts the monitor thread. Each OS event goes to `tx`. The thread runs until the process
/// ends.
pub fn spawn_macos_event_monitor(
    tx: UnboundedSender<EnvEvent>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    spawn_with_names(
        tx,
        vec![
            (
                SCREEN_LOCKED_NOTIFICATION.to_owned(),
                EnvEvent::ScreenLocked,
            ),
            (
                SCREEN_UNLOCKED_NOTIFICATION.to_owned(),
                EnvEvent::ScreenUnlocked,
            ),
        ],
        true,
    )
}

/// Like [`spawn_macos_event_monitor`] with other notification names (tests use private ones).
#[doc(hidden)]
pub fn spawn_with_names(
    tx: UnboundedSender<EnvEvent>,
    names: Vec<(String, EnvEvent)>,
    watch_power: bool,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("bs-macos-events".to_owned())
        .spawn(move || {
            let ctx: &'static MonitorContext = Box::leak(Box::new(MonitorContext {
                tx,
                names,
                power: Mutex::new(current_power_event()),
            }));
            let observer = ctx as *const MonitorContext as *const c_void;
            // SAFETY: CoreFoundation calls on this thread; the observer and the CFStrings
            // outlive the registrations (the context is leaked, the center retains the names).
            unsafe {
                let center = CFNotificationCenterGetDistributedCenter();
                for (name, _) in &ctx.names {
                    let cf_name = CFString::new(name);
                    CFNotificationCenterAddObserver(
                        center,
                        observer,
                        on_notification,
                        cf_name.as_concrete_TypeRef(),
                        std::ptr::null(),
                        CFNotificationSuspensionBehaviorDeliverImmediately,
                    );
                }
                if watch_power {
                    let source = IOPSNotificationCreateRunLoopSource(
                        on_power_change,
                        observer as *mut c_void,
                    );
                    if source.is_null() {
                        tracing::warn!("could not watch the power source");
                    } else {
                        CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
                    }
                }
                // A run loop with no source returns at once. A timer far in the future keeps it
                // running whatever else could be registered.
                let keep_alive = core_foundation::runloop::CFRunLoopTimer::new(
                    core_foundation::date::CFDate::now().abs_time() + 1.0e9,
                    1.0e9,
                    0,
                    0,
                    keep_alive_tick,
                    std::ptr::null_mut(),
                );
                core_foundation::runloop::CFRunLoop::get_current()
                    .add_timer(&keep_alive, kCFRunLoopDefaultMode);
                CFRunLoopRun();
            }
        })
}

extern "C" fn keep_alive_tick(
    _timer: core_foundation_sys::runloop::CFRunLoopTimerRef,
    _info: *mut c_void,
) {
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_power_sources_map_to_events() {
        assert_eq!(
            screen_event_for_notification(SCREEN_LOCKED_NOTIFICATION),
            Some(EnvEvent::ScreenLocked)
        );
        assert_eq!(
            screen_event_for_notification(SCREEN_UNLOCKED_NOTIFICATION),
            Some(EnvEvent::ScreenUnlocked)
        );
        assert_eq!(screen_event_for_notification("other"), None);
        assert_eq!(
            power_event_for_source("AC Power"),
            Some(EnvEvent::PowerAcConnected)
        );
        assert_eq!(
            power_event_for_source("Battery Power"),
            Some(EnvEvent::PowerOnBattery)
        );
        assert_eq!(power_event_for_source("UPS Power"), None);
        // The real power source of this Mac maps to an event.
        assert!(current_power_event().is_some());
    }
}
