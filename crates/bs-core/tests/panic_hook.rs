//! The panic hook logs a panic with its location and a backtrace (review-3 OPS-PANIC).

use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn panic_is_logged_with_location_and_backtrace() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    bs_core::panic_hook::install_panic_hook();

    let result = std::panic::catch_unwind(|| panic!("boom from the test"));
    assert!(result.is_err());

    let bytes = captured.0.lock().expect("lock").clone();
    let log = String::from_utf8(bytes).expect("utf8");
    assert!(log.contains("panic: boom from the test"), "{log}");
    assert!(log.contains("panic_hook.rs"), "location missing: {log}");
    assert!(log.contains("backtrace="), "backtrace missing: {log}");
}
