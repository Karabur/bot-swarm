//! Process panic hook that records panics through `tracing` (review-3 OPS-PANIC).
//!
//! Without it a panic is printed only to `stderr`, which is lost when the desktop app is
//! started with `open` and never reaches the persistent log file or journald.

use std::backtrace::Backtrace;

/// Installs a panic hook that logs the panic message, location, thread and a full
/// backtrace at `error` level (target `panic`), then runs the previously installed hook
/// so the default `stderr` report is kept.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload_as_str()
            .unwrap_or("<non-string panic payload>");
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_owned());
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>");
        let backtrace = Backtrace::force_capture();
        tracing::error!(
            target: "panic",
            thread = thread_name,
            location = %location,
            backtrace = %backtrace,
            "panic: {message}"
        );
        previous(info);
    }));
}
