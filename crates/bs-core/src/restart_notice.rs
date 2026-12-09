//! Restart notices: a Bot learns that Bot Swarm restarted under its session.
//!
//! A host restart ends everything that lived only in the old process: the running turns
//! (recovery fails them with [`crate::INTERRUPTED_BY_RESTART`] or requeues them), their
//! subagents, and the open access requests of the sessions that ended. A chat session that was
//! idle resumes on its next message with no trace of that. So, after a restart, the **first
//! turn** of every session created before this boot gets a marked notice
//! ([`RESTART_NOTICE_MARKER`]) at the start of its turn input: when and why Bot Swarm
//! restarted, the build change, and what this session lost. The notice goes into the turn
//! input, not the system preamble, so a CLI harness that resumes its conversation sees it as a
//! message.
//!
//! The app declares the boot with [`RestartNotices::begin_boot`] before
//! [`crate::SessionScheduler::recover_interrupted_sessions`]; without a declared boot there is
//! no notice. Recovery records what each session lost and then releases the turns that wait
//! for the notice. Which sessions were told is kept in memory: once per session per boot.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use bs_proto::SessionId;
use chrono::{Local, TimeZone};
use tokio::sync::watch;

/// First words of a restart notice.
pub const RESTART_NOTICE_MARKER: &str = "[Bot Swarm restarted]";

/// `event` of the `system` session event that records a restart notice in the session log.
pub const RESTART_NOTICE_SESSION_EVENT: &str = "restart_notice";

/// The longest a turn waits for restart recovery to list what its session lost.
const RECOVERY_WAIT: Duration = Duration::from_secs(30);

/// Why Bot Swarm restarted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartReason {
    /// The user approved self-update `request_id`, and its new build runs now.
    SelfUpdateActive { request_id: String },
    /// Self-update `request_id` installed `failed_build_id`, which did not start; the previous
    /// build runs again.
    SelfUpdateRolledBack {
        request_id: String,
        failed_build_id: String,
    },
    /// Any other restart. `clean_shutdown` is `Some(false)` when the previous run did not
    /// record a clean shutdown (a crash or a forced quit), `None` when that is not known.
    Restart { clean_shutdown: Option<bool> },
}

/// What the app knows about this boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootInfo {
    /// When this boot started. Sessions created before it get a notice.
    pub booted_at_ms: i64,
    /// Build that runs now, if known.
    pub build_id: Option<String>,
    /// Build of the previous run. `None` when the previous run left no readable record.
    pub previous_build_id: Option<String>,
    pub reason: RestartReason,
}

#[derive(Default)]
struct State {
    boot: Option<BootInfo>,
    /// What each session lost in the restart, one line per item.
    losses: HashMap<SessionId, Vec<String>>,
    /// Sessions that got their notice in this boot.
    told: HashSet<SessionId>,
}

/// The restart notices of one boot. Shared by the scheduler and its chat and background lanes.
pub struct RestartNotices {
    state: Mutex<State>,
    /// `true` once recovery has recorded every loss (or when there is nothing to wait for).
    recovered: watch::Sender<bool>,
}

impl Default for RestartNotices {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for RestartNotices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestartNotices")
            .field("boot", &self.boot())
            .finish_non_exhaustive()
    }
}

impl RestartNotices {
    /// No boot declared: no notices.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            recovered: watch::Sender::new(true),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Declares this boot. Turns of sessions created before it wait (briefly) until restart
    /// recovery has listed what they lost.
    pub fn begin_boot(&self, boot: BootInfo) {
        let mut state = self.lock();
        *state = State {
            boot: Some(boot),
            ..State::default()
        };
        self.recovered.send_replace(false);
    }

    /// The declared boot, if any.
    pub fn boot(&self) -> Option<BootInfo> {
        self.lock().boot.clone()
    }

    /// Records one thing that `session_id` lost in the restart.
    pub fn record_loss(&self, session_id: &SessionId, line: impl Into<String>) {
        self.lock()
            .losses
            .entry(session_id.clone())
            .or_default()
            .push(line.into());
    }

    /// Restart recovery is done: turns that wait for their notice go on.
    pub fn recovery_done(&self) {
        self.recovered.send_replace(true);
    }

    /// The notice for the next turn of `session_id` (created at `created_at_ms`), once per
    /// session per boot. `None` without a declared boot, for a session created after the boot,
    /// and for a session that was already told.
    pub async fn take(&self, session_id: &SessionId, created_at_ms: i64) -> Option<String> {
        {
            let state = self.lock();
            let boot = state.boot.as_ref()?;
            if created_at_ms >= boot.booted_at_ms || state.told.contains(session_id) {
                return None;
            }
        }
        let mut recovered = self.recovered.subscribe();
        if tokio::time::timeout(RECOVERY_WAIT, recovered.wait_for(|done| *done))
            .await
            .is_err()
        {
            tracing::warn!(session_id = %session_id, "restart recovery is slow; the restart notice may miss some losses");
        }
        let mut state = self.lock();
        let boot = state.boot.clone()?;
        if !state.told.insert(session_id.clone()) {
            return None;
        }
        let losses = state.losses.remove(session_id).unwrap_or_default();
        Some(render_notice(&boot, &losses))
    }
}

/// `input` with `notice` in front of it.
pub fn with_restart_notice(notice: &str, input: &str) -> String {
    format!("{notice}\n\n{input}")
}

fn local_time(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms) {
        chrono::LocalResult::Single(t) | chrono::LocalResult::Ambiguous(t, _) => {
            t.format("%Y-%m-%d %H:%M:%S %:z").to_string()
        }
        chrono::LocalResult::None => format!("{ms} ms after the Unix epoch"),
    }
}

/// The text of a restart notice.
pub fn render_notice(boot: &BootInfo, losses: &[String]) -> String {
    let build = match (boot.previous_build_id.as_deref(), boot.build_id.as_deref()) {
        (Some(old), Some(new)) if old == new => format!("same build `{new}`"),
        (Some(old), Some(new)) => format!("build `{old}` → `{new}`"),
        (Some(old), None) => format!("build `{old}` → an unknown build"),
        (None, Some(new)) => {
            format!("the previous build is unknown; build `{new}` runs now")
        }
        (None, None) => "the previous build is unknown".to_owned(),
    };
    let mut lines = vec![format!(
        "{RESTART_NOTICE_MARKER} at {}; {build}.",
        local_time(boot.booted_at_ms)
    )];
    lines.push(match &boot.reason {
        RestartReason::SelfUpdateActive { request_id } => format!(
            "Reason: self-update `{request_id}` is active. The user approved it, and its new \
             build runs now."
        ),
        RestartReason::SelfUpdateRolledBack {
            request_id,
            failed_build_id,
        } => format!(
            "Reason: self-update `{request_id}` was rolled back. Its build `{failed_build_id}` \
             did not start, and Bot Swarm went back to the previous build."
        ),
        RestartReason::Restart {
            clean_shutdown: Some(false),
        } => "Reason: restart. Bot Swarm did not shut down cleanly before it (a crash or a \
              forced quit)."
            .to_owned(),
        RestartReason::Restart { .. } => "Reason: restart.".to_owned(),
    });
    if losses.is_empty() {
        lines.push("This session lost nothing that was running.".to_owned());
    } else {
        lines.push("What this session lost:".to_owned());
        lines.extend(losses.iter().map(|line| format!("- {line}")));
    }
    lines.push(
        "This message is from Bot Swarm, not from the user. Take it into account, and tell \
         the user if it matters for their work. The input of this turn follows."
            .to_owned(),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boot(previous: Option<&str>, reason: RestartReason) -> BootInfo {
        BootInfo {
            booted_at_ms: 1_000,
            build_id: Some("new".to_owned()),
            previous_build_id: previous.map(str::to_owned),
            reason,
        }
    }

    #[tokio::test]
    async fn a_session_is_told_once_and_only_when_it_is_older_than_the_boot() {
        let notices = RestartNotices::new();
        let old = SessionId::new("sess_old");
        let young = SessionId::new("sess_young");
        assert_eq!(notices.take(&old, 1).await, None, "no boot declared");

        notices.begin_boot(boot(
            Some("old"),
            RestartReason::Restart {
                clean_shutdown: Some(false),
            },
        ));
        notices.record_loss(&old, "your task `t` failed");
        notices.recovery_done();

        let text = notices.take(&old, 999).await.expect("notice");
        assert!(text.starts_with(RESTART_NOTICE_MARKER), "{text}");
        assert!(text.contains("build `old` → `new`"), "{text}");
        assert!(text.contains("did not shut down cleanly"), "{text}");
        assert!(text.contains("- your task `t` failed"), "{text}");
        assert!(text.contains("This message is from Bot Swarm, not from the user."));
        assert_eq!(notices.take(&old, 999).await, None, "once per boot");
        assert_eq!(
            notices.take(&young, 1_000).await,
            None,
            "created after boot"
        );
    }

    #[tokio::test]
    async fn a_turn_waits_for_recovery_to_list_the_losses() {
        let notices = std::sync::Arc::new(RestartNotices::new());
        let session = SessionId::new("sess_old");
        notices.begin_boot(boot(
            None,
            RestartReason::SelfUpdateActive {
                request_id: "sup_1".to_owned(),
            },
        ));
        let waiting = {
            let notices = std::sync::Arc::clone(&notices);
            let session = session.clone();
            tokio::spawn(async move { notices.take(&session, 1).await })
        };
        tokio::task::yield_now().await;
        notices.record_loss(&session, "late loss");
        notices.recovery_done();
        let text = waiting.await.unwrap().expect("notice");
        assert!(text.contains("- late loss"), "{text}");
        assert!(text.contains("self-update `sup_1` is active"), "{text}");
        assert!(text.contains("the previous build is unknown"), "{text}");
    }

    #[test]
    fn the_build_line_names_the_same_build_and_a_rollback() {
        let text = render_notice(
            &BootInfo {
                booted_at_ms: 0,
                build_id: Some("a".to_owned()),
                previous_build_id: Some("a".to_owned()),
                reason: RestartReason::SelfUpdateRolledBack {
                    request_id: "sup_2".to_owned(),
                    failed_build_id: "b".to_owned(),
                },
            },
            &[],
        );
        assert!(text.contains("same build `a`"), "{text}");
        assert!(
            text.contains("self-update `sup_2` was rolled back"),
            "{text}"
        );
        assert!(text.contains("lost nothing"), "{text}");
    }
}
