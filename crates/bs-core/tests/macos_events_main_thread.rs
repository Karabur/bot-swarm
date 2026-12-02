//! Distributed notifications reach the macOS event monitor when the main thread runs its run
//! loop, as in the desktop app (`T4.2`). This test has no libtest harness, because only `main`
//! runs on the main thread.

#[cfg(target_os = "macos")]
fn main() {
    use bs_core::triggers::macos_events::spawn_with_names;
    use bs_core::EnvEvent;
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    use core_foundation_sys::notification_center::{
        kCFNotificationDeliverImmediately, CFNotificationCenterGetDistributedCenter,
        CFNotificationCenterPostNotificationWithOptions,
    };
    use core_foundation_sys::runloop::{kCFRunLoopDefaultMode, CFRunLoopRunInMode};

    // A private test name, so no other app reacts to it.
    let name = format!("dev.botswarm.test.{}", ulid::Ulid::new());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let _thread = spawn_with_names(tx, vec![(name.clone(), EnvEvent::ScreenUnlocked)], false)
        .expect("monitor thread starts");
    std::thread::sleep(std::time::Duration::from_millis(200));
    let cf_name = CFString::new(&name);
    for _ in 0..50 {
        // SAFETY: posting with a valid CFString name, then running this (main) thread's loop.
        unsafe {
            CFNotificationCenterPostNotificationWithOptions(
                CFNotificationCenterGetDistributedCenter(),
                cf_name.as_concrete_TypeRef(),
                std::ptr::null(),
                std::ptr::null(),
                kCFNotificationDeliverImmediately,
            );
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0);
        }
        if let Ok(event) = rx.try_recv() {
            assert_eq!(event, EnvEvent::ScreenUnlocked);
            println!("macos_events_main_thread: ok");
            return;
        }
    }
    panic!("the posted notification did not reach the monitor");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
