//! Structured logging / `journald` / syslog initialization for the headless daemon (`NFR-U4`).

use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// Active logging backend selected at daemon startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogBackend {
    /// Linux `systemd-journald` native socket (`tracing-journald`).
    Journald,
    /// Structured JSON lines on `stderr` (containers / log shippers).
    JsonStderr,
    /// Compact syslog-friendly text formatting on `stderr` (`launchd` / supervisor fallback).
    CompactStderr,
}

/// Initializes `tracing_subscriber` for the headless daemon.
///
/// On Linux, attempts to connect to `systemd-journald` (`tracing_journald::layer()`) first and
/// falls back cleanly to structured JSON or compact `stderr` logging if the journald socket is
/// unavailable (e.g., inside containers). Safe to invoke multiple times (subsequent calls are no-ops).
pub fn init_headless_logging(json_stderr: bool) -> LogBackend {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    #[cfg(target_os = "linux")]
    {
        if !json_stderr {
            if let Ok(journald_layer) = tracing_journald::layer() {
                let _ = tracing_subscriber::registry()
                    .with(filter)
                    .with(journald_layer)
                    .try_init();
                return LogBackend::Journald;
            }
        }
    }

    if json_stderr {
        let fmt_layer = tracing_subscriber::fmt::layer()
            .json()
            .with_writer(std::io::stderr);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(fmt_layer)
            .try_init();
        LogBackend::JsonStderr
    } else {
        let fmt_layer = tracing_subscriber::fmt::layer()
            .compact()
            .with_target(true)
            .with_writer(std::io::stderr);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(fmt_layer)
            .try_init();
        LogBackend::CompactStderr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_headless_logging_does_not_panic_and_selects_valid_backend() {
        let backend = init_headless_logging(true);
        assert_eq!(backend, LogBackend::JsonStderr);
    }
}
