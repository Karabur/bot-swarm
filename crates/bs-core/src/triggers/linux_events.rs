//! Linux `systemd-logind` & `UPower` D-Bus signal parser and zero-FFI monitor (`T8.1`, `FR-U4`).
//!
//! Uses `gdbus monitor --system` (or `busctl monitor --system` fallback) on Linux so
//! minimal/headless systems require zero C D-Bus build dependencies.

use crate::error::Result;
use crate::triggers::{EnvEvent, EnvTriggerEngine};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Parsed D-Bus system signal emitted by `org.freedesktop.login1` or `org.freedesktop.UPower`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxDbusSignal {
    /// `org.freedesktop.login1.Session` `Lock` signal.
    SessionLock,
    /// `org.freedesktop.login1.Session` `Unlock` signal.
    SessionUnlock,
    /// `org.freedesktop.login1.Manager` `PrepareForSleep(going_to_sleep)` signal.
    PrepareForSleep {
        /// `true` when entering sleep, `false` when waking from sleep.
        going_to_sleep: bool,
    },
    /// `org.freedesktop.UPower` `OnBattery` property change.
    UPowerOnBattery {
        /// `true` when running on battery, `false` when AC power is connected.
        on_battery: bool,
    },
}

impl LinuxDbusSignal {
    /// Converts this D-Bus signal into a normalized [`EnvEvent`], if actionable.
    ///
    /// `PrepareForSleep { going_to_sleep: true }` returns `None`; waking (`false`)
    /// emits [`EnvEvent::NodeOnline`].
    pub fn to_env_event(&self) -> Option<EnvEvent> {
        match self {
            Self::SessionLock => Some(EnvEvent::ScreenLocked),
            Self::SessionUnlock => Some(EnvEvent::ScreenUnlocked),
            Self::PrepareForSleep {
                going_to_sleep: false,
            } => Some(EnvEvent::NodeOnline),
            Self::PrepareForSleep {
                going_to_sleep: true,
            } => None,
            Self::UPowerOnBattery { on_battery: true } => Some(EnvEvent::PowerOnBattery),
            Self::UPowerOnBattery { on_battery: false } => Some(EnvEvent::PowerAcConnected),
        }
    }
}

/// Parses a single line from `gdbus monitor --system` or `busctl monitor` into a [`LinuxDbusSignal`].
pub fn parse_logind_dbus_line(line: &str) -> Option<LinuxDbusSignal> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains("org.freedesktop.login1.Session") {
        // Check `Unlock` before `Lock` since `"Unlock"` contains `"Lock"` as a suffix.
        if contains_dbus_member(trimmed, "Unlock") {
            return Some(LinuxDbusSignal::SessionUnlock);
        }
        if contains_dbus_member(trimmed, "Lock") {
            return Some(LinuxDbusSignal::SessionLock);
        }
    }

    if trimmed.contains("org.freedesktop.login1.Manager")
        && contains_dbus_member(trimmed, "PrepareForSleep")
    {
        if let Some(going_to_sleep) = extract_bool_after(trimmed, "PrepareForSleep") {
            return Some(LinuxDbusSignal::PrepareForSleep { going_to_sleep });
        }
    }

    if trimmed.contains("org.freedesktop.UPower") && contains_dbus_member(trimmed, "OnBattery") {
        if let Some(on_battery) = extract_bool_after(trimmed, "OnBattery") {
            return Some(LinuxDbusSignal::UPowerOnBattery { on_battery });
        }
    }

    None
}

/// Parses and maps a D-Bus monitor output line directly into an [`EnvEvent`].
pub fn map_logind_dbus_line(line: &str) -> Option<EnvEvent> {
    parse_logind_dbus_line(line).and_then(|sig| sig.to_env_event())
}

/// Streams lines from `reader`, mapping recognized `logind`/`UPower` signals into `engine`.
///
/// Returns the number of normalized [`EnvEvent`]s dispatched to `engine`.
pub async fn process_dbus_lines<R: AsyncBufRead + Unpin>(
    reader: R,
    engine: &EnvTriggerEngine,
) -> Result<usize> {
    let mut lines = reader.lines();
    let mut dispatched = 0usize;
    while let Some(line) = lines.next_line().await? {
        if let Some(event) = map_logind_dbus_line(&line) {
            engine.handle_event(event).await?;
            dispatched += 1;
        }
    }
    Ok(dispatched)
}

fn contains_dbus_member(haystack: &str, member: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mlen = member.len();
    for (idx, _) in haystack.match_indices(member) {
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let after_idx = idx + mlen;
        let after_ok = after_idx >= bytes.len() || !bytes[after_idx].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
    }
    false
}

fn extract_bool_after(haystack: &str, key: &str) -> Option<bool> {
    let idx = haystack.find(key)?;
    let tail = &haystack[idx + key.len()..];
    for token in tail.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.eq_ignore_ascii_case("true") {
            return Some(true);
        }
        if token.eq_ignore_ascii_case("false") {
            return Some(false);
        }
    }
    None
}

#[cfg(target_os = "linux")]
mod linux_monitor {
    use super::process_dbus_lines;
    use crate::triggers::EnvTriggerEngine;
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::sync::Arc;
    use tokio::io::BufReader;
    use tokio::process::Command;
    use tokio::sync::watch;

    fn find_in_path(bin: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        std::env::split_paths(&path_var)
            .map(|dir| dir.join(bin))
            .find(|p| p.is_file())
    }

    async fn run_monitor_cmd(
        program: PathBuf,
        args: Vec<String>,
        engine: Arc<EnvTriggerEngine>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let mut cmd = Command::new(&program);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(
                    program = %program.display(),
                    error = %err,
                    "failed to spawn Linux D-Bus monitor"
                );
                return;
            }
        };

        let Some(stdout) = child.stdout.take() else {
            return;
        };
        let reader = BufReader::new(stdout);

        tokio::select! {
            res = process_dbus_lines(reader, &engine) => {
                if let Err(err) = res {
                    tracing::warn!(program = %program.display(), error = %err, "Linux D-Bus monitor stream error");
                }
            }
            _ = shutdown.changed() => {
                let _ = child.kill().await;
            }
        }
    }

    /// Spawns background `gdbus monitor --system` (or `busctl monitor` fallback) tasks
    /// forwarding `org.freedesktop.login1` and `org.freedesktop.UPower` events into `engine`.
    pub fn spawn_linux_dbus_monitor(
        engine: Arc<EnvTriggerEngine>,
        shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            if let Some(gdbus) = find_in_path("gdbus") {
                let login1 = run_monitor_cmd(
                    gdbus.clone(),
                    vec![
                        "monitor".to_owned(),
                        "--system".to_owned(),
                        "--dest".to_owned(),
                        "org.freedesktop.login1".to_owned(),
                    ],
                    Arc::clone(&engine),
                    shutdown.clone(),
                );
                let upower = run_monitor_cmd(
                    gdbus,
                    vec![
                        "monitor".to_owned(),
                        "--system".to_owned(),
                        "--dest".to_owned(),
                        "org.freedesktop.UPower".to_owned(),
                    ],
                    engine,
                    shutdown,
                );
                tokio::join!(login1, upower);
                return;
            }

            if let Some(busctl) = find_in_path("busctl") {
                run_monitor_cmd(
                    busctl,
                    vec![
                        "monitor".to_owned(),
                        "--system".to_owned(),
                        "--match".to_owned(),
                        "sender='org.freedesktop.login1'".to_owned(),
                        "--match".to_owned(),
                        "sender='org.freedesktop.UPower'".to_owned(),
                    ],
                    engine,
                    shutdown,
                )
                .await;
                return;
            }

            tracing::warn!("neither `gdbus` nor `busctl` found on PATH; Linux D-Bus environment triggers disabled");
        })
    }
}

#[cfg(target_os = "linux")]
pub use linux_monitor::spawn_linux_dbus_monitor;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_gate::AllowAllV1PolicyGate;
    use crate::scheduler::{
        BoxFuture, CancellationToken, SessionExecutor, SessionScheduler, SessionTurnContext,
        SessionTurnResult,
    };
    use crate::triggers::scheduler::ManualTestClock;
    use crate::world_hub::WorldHub;
    use anyhow::Result;
    use bs_proto::{
        BotId, BotManifest, EnvEventKind, NodeId, ProjectId, TriggerAction, TriggerSpec,
    };
    use bs_sandbox::WorktreeManager;
    use bs_storage::StorageDb;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tokio::io::BufReader;

    struct RecordingExecutor {
        prompts: Mutex<Vec<String>>,
    }

    impl RecordingExecutor {
        fn new() -> Self {
            Self {
                prompts: Mutex::new(Vec::new()),
            }
        }
    }

    impl SessionExecutor for RecordingExecutor {
        fn execute_turn(
            &self,
            ctx: SessionTurnContext,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, crate::error::Result<SessionTurnResult>> {
            Box::pin(async move {
                self.prompts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(ctx.input_prompt);
                Ok(SessionTurnResult::completed("ok"))
            })
        }
    }

    #[test]
    fn parses_logind_and_upower_dbus_lines_accurately() {
        let lock_line =
            "/org/freedesktop/login1/session/_32: org.freedesktop.login1.Session.Lock ()";
        assert_eq!(
            parse_logind_dbus_line(lock_line),
            Some(LinuxDbusSignal::SessionLock)
        );
        assert_eq!(
            map_logind_dbus_line(lock_line),
            Some(EnvEvent::ScreenLocked)
        );

        let unlock_line =
            "/org/freedesktop/login1/session/_32: org.freedesktop.login1.Session.Unlock ()";
        assert_eq!(
            parse_logind_dbus_line(unlock_line),
            Some(LinuxDbusSignal::SessionUnlock)
        );
        assert_eq!(
            map_logind_dbus_line(unlock_line),
            Some(EnvEvent::ScreenUnlocked)
        );

        let sleep_enter =
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep (true,)";
        assert_eq!(
            parse_logind_dbus_line(sleep_enter),
            Some(LinuxDbusSignal::PrepareForSleep {
                going_to_sleep: true
            })
        );
        assert_eq!(map_logind_dbus_line(sleep_enter), None);

        let sleep_wake =
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep (false,)";
        assert_eq!(
            parse_logind_dbus_line(sleep_wake),
            Some(LinuxDbusSignal::PrepareForSleep {
                going_to_sleep: false
            })
        );
        assert_eq!(map_logind_dbus_line(sleep_wake), Some(EnvEvent::NodeOnline));

        let on_battery = "/org/freedesktop/UPower: org.freedesktop.DBus.Properties.PropertiesChanged ('org.freedesktop.UPower', {'OnBattery': <true>}, @as [])";
        assert_eq!(
            parse_logind_dbus_line(on_battery),
            Some(LinuxDbusSignal::UPowerOnBattery { on_battery: true })
        );
        assert_eq!(
            map_logind_dbus_line(on_battery),
            Some(EnvEvent::PowerOnBattery)
        );

        let on_ac = "/org/freedesktop/UPower: org.freedesktop.DBus.Properties.PropertiesChanged ('org.freedesktop.UPower', {'OnBattery': <false>, 'LidIsClosed': <true>}, @as [])";
        assert_eq!(
            parse_logind_dbus_line(on_ac),
            Some(LinuxDbusSignal::UPowerOnBattery { on_battery: false })
        );
        assert_eq!(
            map_logind_dbus_line(on_ac),
            Some(EnvEvent::PowerAcConnected)
        );

        assert_eq!(parse_logind_dbus_line("unrelated noise"), None);
    }

    #[tokio::test]
    async fn linux_dbus_signals_dispatch_into_env_trigger_engine() -> Result<()> {
        let dir = TempDir::new()?;
        let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
        let node_id = NodeId::new("node_linux_test");
        let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
        let gate = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
        let exec = Arc::new(RecordingExecutor::new());
        let sess_sched = Arc::new(SessionScheduler::new(
            node_id.clone(),
            db.clone(),
            hub,
            gate.clone(),
            Arc::clone(&exec) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        ));

        let clock = Arc::new(ManualTestClock::new(1_767_225_600_000));
        let paused = Arc::new(AtomicBool::new(false));
        let engine = EnvTriggerEngine::new(node_id, db.clone(), sess_sched, gate, clock, paused);

        let proj_id = ProjectId::new("proj_linux");
        let bot_id = BotId::new("bot_linux");
        let manifest = BotManifest {
            id: Some(bot_id.clone()),
            name: "LinuxWatcher".to_owned(),
            role: None,
            harness: "claude".to_owned(),
            max_concurrent_sessions: 4,
            triggers: vec![
                TriggerSpec::Environment {
                    id: Some("on_unlock".to_owned()),
                    event: EnvEventKind::ScreenUnlocked,
                    cooldown_sec: None,
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "Screen unlocked".to_owned(),
                    },
                },
                TriggerSpec::Environment {
                    id: Some("on_lock".to_owned()),
                    event: EnvEventKind::ScreenLocked,
                    cooldown_sec: None,
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "Screen locked".to_owned(),
                    },
                },
                TriggerSpec::Environment {
                    id: Some("on_wake".to_owned()),
                    event: EnvEventKind::NodeOnline,
                    cooldown_sec: None,
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "System woke".to_owned(),
                    },
                },
                TriggerSpec::Environment {
                    id: Some("on_battery".to_owned()),
                    event: EnvEventKind::PowerOnBattery,
                    cooldown_sec: None,
                    action: TriggerAction::SessionPrompt {
                        session_prompt: "Switched to battery".to_owned(),
                    },
                },
            ],
            allowed_secrets: Vec::new(),
            cli_mode: None,
            model: None,
            effort: None,
            coordinator: false,
        };
        engine.register_trusted_manifest(Some(proj_id), bot_id, &manifest);

        let stream = concat!(
            "/org/freedesktop/login1/session/_32: org.freedesktop.login1.Session.Lock ()\n",
            "/org/freedesktop/login1/session/_32: org.freedesktop.login1.Session.Unlock ()\n",
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep (true,)\n",
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep (false,)\n",
            "/org/freedesktop/UPower: org.freedesktop.DBus.Properties.PropertiesChanged ('org.freedesktop.UPower', {'OnBattery': <true>}, @as [])\n",
        );

        let count = process_dbus_lines(BufReader::new(stream.as_bytes()), &engine).await?;
        assert_eq!(count, 4);

        let sessions = db
            .sessions()
            .list_sessions(Some(&ProjectId::new("proj_linux")), None)
            .await?;
        assert_eq!(sessions.len(), 4);
        assert!(sessions.iter().any(|s| s.title.contains("on_lock")));
        assert!(sessions.iter().any(|s| s.title.contains("on_unlock")));
        assert!(sessions.iter().any(|s| s.title.contains("on_wake")));
        assert!(sessions.iter().any(|s| s.title.contains("on_battery")));
        Ok(())
    }
}
