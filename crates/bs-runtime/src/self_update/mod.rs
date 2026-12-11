//! Self-update: a Bot changes Bot Swarm, and Core builds and installs the change after the
//! user approves it.
//!
//! The Bot has two tools, and only in a session where the `bundled.sandbox.self-dev` extension
//! is active: `self_update.request` and `self_update.status`. Everything dangerous is done by
//! this module, never by the Bot:
//!
//! 1. **Request.** The Bot names nothing but a summary. Core takes the commit from the `HEAD`
//!    of the session's task worktree.
//! 2. **Build.** Core builds that commit in its own sandbox ([`pipeline`]): no network, no
//!    secrets, its own build folders.
//! 3. **Approval.** The trusted approval panel shows the diff against the *running build*,
//!    the sensitive areas it touches ([`classify`]) and the build result. A sensitive area
//!    makes the approval need Touch ID.
//! 4. **Install.** After approval Core installs the bundle that it built ([`install`]), merges
//!    the branch into the user's checkout when that is a fast-forward, and gives the app a
//!    [`RestartPlan`]. The app restarts into the new build and goes back to the previous one
//!    if the new build does not start.
//!
//! One request builds or installs at a time. A new request replaces one that waits for
//! approval.

#[cfg(test)]
mod callback_tests;
pub mod classify;
pub mod install;
pub mod pipeline;
pub mod store;
pub(crate) mod tools;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use bs_core::{ChatTurnOrigin, RestartReason, SessionScheduler, WorldHub};
use bs_proto::SessionId;
use bs_sandbox::SandboxRunner;
use bs_storage::{NewAuditLog, StorageDb};
use serde::Serialize;
use thiserror::Error;

use crate::config::RuntimeConfig;
pub use classify::Flag;
pub use install::{HostInstall, RestartPlan};
pub use pipeline::{BuildArea, BuildEnv, BuildError, BuildOutcome, BuildProfile};
pub use store::{CommitLine, FileChange, UpdateRequest, UpdateStatus};
use store::{RequestStore, DIFF_FILE, LOG_FILE};

/// Name of the tool that asks for a self-update.
pub const TOOL_SELF_UPDATE_REQUEST: &str = "self_update.request";
/// Name of the tool that reads the state of a self-update.
pub const TOOL_SELF_UPDATE_STATUS: &str = "self_update.status";
/// `event` of the `system` session event that reports a self-update to its session.
pub const SELF_UPDATE_SESSION_EVENT: &str = "self_update";

/// Longest summary that a Bot may give.
const MAX_SUMMARY_CHARS: usize = 2000;
/// Largest diff that is stored.
const MAX_STORED_DIFF_BYTES: usize = 8 * 1024 * 1024;
/// Largest diff text that the approval panel receives.
const MAX_SHOWN_DIFF_CHARS: usize = 400_000;
/// Build log text that the approval panel receives.
const SHOWN_LOG_CHARS: usize = 6000;
/// Most commits listed in a request.
const MAX_LISTED_COMMITS: &str = "200";
/// File in the work area that names the request the area belongs to.
const WORK_OWNER_FILE: &str = "request-id";
/// Start of the message of a build that Core could not prepare.
const SETUP_FAILURE_PREFIX: &str =
    "Core could not prepare the build. This is not a fault of the commit:";
/// File in the build area that holds the [`RestartPlan`] until the next start confirms it.
const ACTIVATION_FILE: &str = "activation.json";

/// Why a self-update call did not succeed. The text is for the caller (a Bot or the user).
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct SelfUpdateError(pub String);

fn refuse<T>(message: impl Into<String>) -> Result<T, SelfUpdateError> {
    Err(SelfUpdateError(message.into()))
}

/// What a Bot's request carries. Core fills every field but `summary` from the session record.
#[derive(Debug, Clone)]
pub struct RequestInput {
    pub session_id: SessionId,
    pub origin_session_id: Option<SessionId>,
    pub bot_id: Option<String>,
    pub project_id: Option<String>,
    /// The user's checkout of the repository (the project's repository root).
    pub repo_root: PathBuf,
    /// The session's task worktree. Its `HEAD` is the commit to build.
    pub worktree: PathBuf,
    pub branch: Option<String>,
    pub summary: String,
}

/// What a new request is made from: who asks, and the commit to build.
struct Seed {
    session_id: SessionId,
    origin_session_id: Option<String>,
    bot_id: Option<String>,
    project_id: Option<String>,
    repo_root: PathBuf,
    branch: Option<String>,
    summary: String,
    commit: String,
}

/// A request as the approval panel shows it.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalView {
    pub request: UpdateRequest,
    /// The diff against the running build (cut when it is very long).
    pub diff: String,
    pub diff_truncated: bool,
    /// The end of the build log.
    pub log_tail: String,
}

/// Frees the busy slot of request `id` when the build or install ends, also on an early
/// return. It frees the slot only while the slot still belongs to that request.
struct BusyGuard<'a> {
    service: &'a SelfUpdateService,
    id: String,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        let mut busy = self.service.busy.lock().unwrap_or_else(|p| p.into_inner());
        if busy.as_deref() == Some(self.id.as_str()) {
            *busy = None;
        }
        drop(busy);
        self.service.changed.notify_waiters();
    }
}

/// The self-update service of one node.
pub struct SelfUpdateService {
    /// What a build needs, or why builds cannot run on this node.
    env: Result<BuildEnv, String>,
    area: BuildArea,
    store: RequestStore,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    bot_swarm_home: PathBuf,
    host: RwLock<Option<HostInstall>>,
    /// Sessions whose current turn has the self-dev extension active.
    enabled_sessions: Mutex<HashSet<SessionId>>,
    /// The request that builds or installs now.
    busy: Mutex<Option<String>>,
    /// Wakes callers that wait for a request to change.
    changed: tokio::sync::Notify,
    /// Queues the callback turn in the chat that asked ([`Self::attach_scheduler`]).
    scheduler: RwLock<Option<Weak<SessionScheduler>>>,
}

impl std::fmt::Debug for SelfUpdateService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelfUpdateService")
            .field("area", &self.area)
            .finish_non_exhaustive()
    }
}

impl SelfUpdateService {
    /// The service for the node of `config`.
    pub fn new(
        config: &RuntimeConfig,
        sandbox: &Result<Arc<dyn SandboxRunner>, String>,
        db: StorageDb,
        world_hub: Arc<WorldHub>,
    ) -> Arc<Self> {
        let env = match (sandbox, &config.user_home) {
            (Err(reason), _) => Err(format!("the kernel sandbox is not available: {reason}")),
            (_, None) => Err("the user's home folder is not known".to_owned()),
            (Ok(sandbox), Some(user_home)) => Ok(BuildEnv {
                bot_swarm_home: config.bot_swarm_home.clone(),
                user_home: user_home.clone(),
                search_path: config.search_path.clone(),
                sandbox: Arc::clone(sandbox),
            }),
        };
        let area = BuildArea::new(&config.bot_swarm_home);
        Arc::new(Self {
            env,
            store: RequestStore::new(area.requests()),
            area,
            db,
            world_hub,
            bot_swarm_home: config.bot_swarm_home.clone(),
            host: RwLock::new(None),
            enabled_sessions: Mutex::new(HashSet::new()),
            busy: Mutex::new(None),
            changed: tokio::sync::Notify::new(),
            scheduler: RwLock::new(None),
        })
    }

    /// Records whether the self-dev extension is active for the current turn of `session`.
    pub fn set_session_enabled(&self, session: &SessionId, enabled: bool) {
        let mut sessions = self
            .enabled_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if enabled {
            sessions.insert(session.clone());
        } else {
            sessions.remove(session);
        }
    }

    /// Whether `session` may see and call the self-update tools.
    pub fn session_enabled(&self, session: &SessionId) -> bool {
        self.enabled_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(session)
    }

    /// Tells the service which versioned install the running app belongs to.
    pub fn attach_host(&self, host: HostInstall) {
        *self.host.write().unwrap_or_else(|p| p.into_inner()) = Some(host);
    }

    /// The versioned install of the running app, if the app runs from one.
    pub fn host(&self) -> Option<HostInstall> {
        self.host.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Lets the service wake the chat that asked for a self-update with a callback turn.
    pub fn attach_scheduler(&self, scheduler: &Arc<SessionScheduler>) {
        *self.scheduler.write().unwrap_or_else(|p| p.into_inner()) =
            Some(Arc::downgrade(scheduler));
    }

    fn scheduler(&self) -> Option<Arc<SessionScheduler>> {
        self.scheduler
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .and_then(Weak::upgrade)
    }

    /// Whether this start, which runs build `running_build_id`, is the restart of an approved
    /// self-update: its new build runs, or the previous build runs again. Reads the activation
    /// record that [`Self::confirm_startup`] closes later; changes nothing.
    pub fn restart_reason(&self, running_build_id: &str) -> Option<RestartReason> {
        let bytes = std::fs::read(self.area.root().join(ACTIVATION_FILE)).ok()?;
        let plan: RestartPlan = serde_json::from_slice(&bytes).ok()?;
        if running_build_id == plan.new_build_id {
            Some(RestartReason::SelfUpdateActive {
                request_id: plan.request_id,
            })
        } else if running_build_id == plan.previous_build_id {
            Some(RestartReason::SelfUpdateRolledBack {
                request_id: plan.request_id,
                failed_build_id: plan.new_build_id,
            })
        } else {
            None
        }
    }

    fn busy_id(&self) -> Option<String> {
        self.busy.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Takes the busy slot for `id`, or says which request holds it.
    fn take_busy(&self, id: &str) -> Result<BusyGuard<'_>, SelfUpdateError> {
        let mut busy = self.busy.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(other) = busy.as_deref() {
            return refuse(format!(
                "Self-update {other} builds or installs now. Wait for it \
                 (`{TOOL_SELF_UPDATE_STATUS}`), then ask again."
            ));
        }
        *busy = Some(id.to_owned());
        Ok(BusyGuard {
            service: self,
            id: id.to_owned(),
        })
    }

    /// The request `id`.
    pub fn get(&self, id: &str) -> Option<UpdateRequest> {
        self.store.load(id)
    }

    /// The newest request of `session`.
    pub fn latest_for_session(&self, session: &SessionId) -> Option<UpdateRequest> {
        self.store
            .list()
            .into_iter()
            .rev()
            .find(|request| request.belongs_to(session))
    }

    /// The requests that wait for the user's decision, oldest first.
    pub fn pending(&self) -> Vec<UpdateRequest> {
        self.store
            .list()
            .into_iter()
            .filter(|request| request.status == UpdateStatus::PendingApproval)
            .collect()
    }

    /// The end of the build log of request `id` (the live log while it builds).
    pub fn log_tail(&self, id: &str, max_chars: usize) -> String {
        let live = self.busy_id().as_deref() == Some(id);
        let text = if live {
            std::fs::read(self.area.work_log())
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        } else {
            self.store.read_text(id, LOG_FILE)
        };
        store::tail(&text, max_chars)
    }

    /// Request `id` with its diff and build log, for the approval panel.
    pub fn approval_view(&self, id: &str) -> Option<ApprovalView> {
        let request = self.store.load(id)?;
        let full = self.store.read_text(id, DIFF_FILE);
        let diff: String = full.chars().take(MAX_SHOWN_DIFF_CHARS).collect();
        let diff_truncated = diff.len() < full.len();
        Some(ApprovalView {
            log_tail: self.log_tail(id, SHOWN_LOG_CHARS),
            diff,
            diff_truncated,
            request,
        })
    }

    /// Waits until request `id` leaves `status`, or `wait` passes. Returns the request as it
    /// is then.
    pub async fn wait_while(
        &self,
        id: &str,
        status: UpdateStatus,
        wait: Duration,
    ) -> Option<UpdateRequest> {
        let deadline = Instant::now() + wait;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            // Register before the check, so a change between the check and the wait is seen.
            notified.as_mut().enable();
            let request = self.store.load(id)?;
            let left = deadline.saturating_duration_since(Instant::now());
            if request.status != status || left.is_zero() {
                return Some(request);
            }
            let _ = tokio::time::timeout(left, notified).await;
        }
    }

    /// The build environment and the install of this app, or why self-update cannot run.
    fn ready(&self) -> Result<(BuildEnv, HostInstall), SelfUpdateError> {
        let env = match &self.env {
            Ok(env) => env.clone(),
            Err(reason) => return refuse(format!("Self-update cannot run here: {reason}.")),
        };
        let Some(host) = self.host() else {
            return refuse(
                "Self-update needs the desktop app from a versioned install (`./run.sh`). \
                 This app does not run from one.",
            );
        };
        Ok((env, host))
    }

    /// Accepts a Bot's request and starts the build. Returns as soon as the build has started.
    pub async fn request(
        self: &Arc<Self>,
        input: RequestInput,
    ) -> Result<UpdateRequest, SelfUpdateError> {
        self.ready()?;
        if !input.worktree.join(pipeline::PACKAGE_SCRIPT).is_file() {
            return refuse("This session's worktree is not a checkout of Bot Swarm.");
        }
        let dirty = pipeline::git(&input.worktree, &["status", "--porcelain"])
            .await
            .map_err(SelfUpdateError)?;
        if !dirty.is_empty() {
            return refuse(format!(
                "The worktree has changes that are not committed ({} path(s)). Core builds a \
                 commit, not the working tree: commit your work, then ask again.",
                dirty.lines().count()
            ));
        }
        let commit = pipeline::git(&input.worktree, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await
            .map_err(SelfUpdateError)?;
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return refuse("Could not read the commit of the worktree.");
        }
        self.start(Seed {
            session_id: input.session_id,
            origin_session_id: input.origin_session_id.map(|s| s.as_str().to_owned()),
            bot_id: input.bot_id,
            project_id: input.project_id,
            repo_root: input.repo_root,
            branch: input.branch,
            summary: input.summary,
            commit,
        })
        .await
    }

    /// Builds the commit of an earlier request again, for the session that made the request
    /// or for the session that started its task. No worktree is needed: the commit is in the
    /// repository, and Core recorded its ID.
    ///
    /// This is for a build that failed for a reason outside the commit (a broken toolchain on
    /// the machine), after the task that made the commit ended.
    pub async fn retry(
        self: &Arc<Self>,
        earlier: &str,
        session: &SessionId,
        summary: Option<String>,
    ) -> Result<UpdateRequest, SelfUpdateError> {
        self.ready()?;
        let Some(old) = self.get(earlier).filter(|old| old.belongs_to(session)) else {
            return refuse(format!(
                "No self-update request `{earlier}` of this session or of its tasks was found."
            ));
        };
        match old.status {
            UpdateStatus::BuildFailed | UpdateStatus::Failed | UpdateStatus::Superseded => {}
            UpdateStatus::Building | UpdateStatus::PendingApproval | UpdateStatus::Installing => {
                return refuse(format!(
                    "Request `{earlier}` is still open. Read it with `{TOOL_SELF_UPDATE_STATUS}`."
                ));
            }
            UpdateStatus::Installed | UpdateStatus::Active => {
                return refuse(format!("Request `{earlier}` is installed already."));
            }
            UpdateStatus::Rejected => {
                return refuse(
                    "The user rejected this commit. Change the code in a task, commit, and ask \
                     from that task.",
                );
            }
            UpdateStatus::RolledBack => {
                return refuse(
                    "The build of this commit did not start. Find the cause, fix it in a \
                     task, commit, and ask from that task.",
                );
            }
        }
        let rev = format!("{}^{{commit}}", old.commit);
        if pipeline::git(&old.repo_root, &["cat-file", "-e", rev.as_str()])
            .await
            .is_err()
        {
            return refuse(format!(
                "Commit {} is not in the repository any more. Make the change again in a task.",
                &old.commit[..old.commit.len().min(12)]
            ));
        }
        // The task's request goes back to the session that started the task.
        let own = old.session_id.as_deref() == Some(session.as_str());
        self.start(Seed {
            session_id: session.clone(),
            origin_session_id: if own { old.origin_session_id } else { None },
            bot_id: old.bot_id,
            project_id: old.project_id,
            repo_root: old.repo_root,
            branch: old.branch,
            summary: summary.unwrap_or(old.summary),
            commit: old.commit,
        })
        .await
    }

    /// Records a request for `seed.commit` and starts its build.
    async fn start(self: &Arc<Self>, seed: Seed) -> Result<UpdateRequest, SelfUpdateError> {
        let (env, host) = self.ready()?;
        let summary: String = seed
            .summary
            .trim()
            .chars()
            .take(MAX_SUMMARY_CHARS)
            .collect();
        if summary.is_empty() {
            return refuse("Give a short `summary` of what the change does.");
        }

        let id = store::new_request_id();
        let guard = self.take_busy(&id)?;
        let replaced = self.pending();

        let now = chrono::Utc::now().timestamp_millis();
        let mut request = UpdateRequest {
            id: id.clone(),
            created_at_ms: now,
            updated_at_ms: now,
            status: UpdateStatus::Building,
            summary,
            session_id: Some(seed.session_id.as_str().to_owned()),
            origin_session_id: seed.origin_session_id,
            bot_id: seed.bot_id,
            project_id: seed.project_id,
            repo_root: seed.repo_root,
            branch: seed.branch,
            commit: seed.commit,
            base_build_id: Some(host.running_build_id.clone()),
            base_commit: None,
            build_id: None,
            commits: Vec::new(),
            reverts: Vec::new(),
            files: Vec::new(),
            flags: Vec::new(),
            warnings: Vec::new(),
            build_seconds: None,
            message: None,
        };
        let diff = describe_change(&mut request, &host)
            .await
            .map_err(SelfUpdateError)?;
        if request.files.is_empty() {
            return refuse(
                "The commit has no difference from the running build. There is nothing to \
                 install.",
            );
        }
        let paths: Vec<&str> = request.files.iter().map(|f| f.path.as_str()).collect();
        if classify::is_skin_only(&paths) {
            return refuse(
                "The commit changes only skin code (packages/bundled/skin-*, packages/skin-sdk). \
                 That needs no app build and no approval: build the skin or the SDK in your \
                 worktree and call `skin.apply`. It puts the change live and fast-forwards the \
                 user's branch to your commit.",
            );
        }
        self.store
            .save(&request)
            .and_then(|()| self.store.write_text(&id, DIFF_FILE, &diff))
            .map_err(|e| SelfUpdateError(format!("Could not store the request: {e}")))?;
        // A newer request replaces one that waits for the user.
        for old in replaced {
            let _ = self.store.update(&old.id, |request| {
                request.status = UpdateStatus::Superseded;
                request.message = Some(format!("Replaced by request {id}."));
                true
            });
        }
        self.audit(
            &request,
            "self_update.request",
            "pending",
            serde_json::json!({}),
        )
        .await;

        // The build owns the busy slot from here.
        std::mem::forget(guard);
        let service = Arc::clone(self);
        let build_id = id.clone();
        tokio::spawn(async move {
            let _guard = BusyGuard {
                service: &service,
                id: build_id.clone(),
            };
            service.run_build(&env, &build_id).await;
        });
        Ok(request)
    }

    /// Builds request `id` and records the result.
    async fn run_build(&self, env: &BuildEnv, id: &str) {
        let Some(request) = self.store.load(id) else {
            return;
        };
        let result = async {
            pipeline::reset_work(&self.area).await?;
            std::fs::write(self.area.work().join(WORK_OWNER_FILE), id)
                .map_err(|e| BuildError::Setup(format!("could not mark the build area: {e}")))?;
            pipeline::build(
                env,
                &self.area,
                &request.repo_root,
                &request.commit,
                BuildProfile::from_env(),
            )
            .await
        }
        .await;
        self.keep_log(id);
        if result.is_err() {
            let _ = pipeline::remove_tree(&self.area.work()).await;
        }
        // The new status and the free slot appear together: a caller that sees the status
        // can decide at once.
        let updated = {
            let mut busy = self.busy.lock().unwrap_or_else(|p| p.into_inner());
            let updated = match &result {
                Ok(outcome) => self.store.update(id, |request| {
                    request.status = UpdateStatus::PendingApproval;
                    request.build_id = Some(outcome.build_id.clone());
                    request.build_seconds = Some(outcome.seconds);
                    true
                }),
                Err(err) => {
                    let message = match err {
                        BuildError::Setup(reason) => format!("{SETUP_FAILURE_PREFIX} {reason}"),
                        step => step.to_string(),
                    };
                    self.store.update(id, |request| {
                        request.status = UpdateStatus::BuildFailed;
                        request.message = Some(message);
                        true
                    })
                }
            };
            *busy = None;
            updated
        };
        let Ok(Some(request)) = updated else {
            tracing::error!(request = %id, "could not record the result of a self-update build");
            return;
        };
        match request.status {
            UpdateStatus::PendingApproval => {
                tracing::info!(request = %id, build = ?request.build_id, "self-update built; waiting for approval");
                self.notify(
                    &request,
                    "The self-update build passed. It waits for the user's approval.",
                )
                .await;
            }
            _ => {
                tracing::warn!(request = %id, reason = ?request.message, "self-update build failed");
                self.notify(
                    &request,
                    &format!(
                        "The self-update build failed: {}",
                        request.message.as_deref().unwrap_or("unknown reason")
                    ),
                )
                .await;
            }
        }
    }

    /// Copies the build log of the work area into the folder of request `id`.
    fn keep_log(&self, id: &str) {
        if let Ok(bytes) = std::fs::read(self.area.work_log()) {
            let text = String::from_utf8_lossy(&bytes);
            let _ = self.store.write_text(id, LOG_FILE, &text);
        }
    }

    /// Whether the work area holds the build of request `id`.
    fn work_belongs_to(&self, id: &str) -> bool {
        std::fs::read_to_string(self.area.work().join(WORK_OWNER_FILE))
            .is_ok_and(|owner| owner.trim() == id)
    }

    /// Why request `id` cannot take a decision: it no longer waits for one.
    fn no_decision(&self, id: &str) -> SelfUpdateError {
        let Some(request) = self.get(id) else {
            return SelfUpdateError("This self-update no longer exists.".to_owned());
        };
        let what = match request.status {
            UpdateStatus::Building => "It is still building.",
            UpdateStatus::BuildFailed => "Its build failed.",
            UpdateStatus::PendingApproval => "Another decision on it runs now.",
            UpdateStatus::Rejected => "It was rejected.",
            UpdateStatus::Superseded => "A newer request replaced it.",
            UpdateStatus::Installing | UpdateStatus::Installed => {
                "It was approved and is installing."
            }
            UpdateStatus::Active => "It was approved and is live.",
            UpdateStatus::Failed => "It was approved, but the install failed. Nothing changed.",
            UpdateStatus::RolledBack => {
                "It was approved, but the new build did not start. The previous build runs again."
            }
        };
        let mut text = format!("This self-update no longer waits for a decision. {what}");
        if let Some(message) = request.message.as_deref().filter(|m| !m.is_empty()) {
            text.push(' ');
            text.push_str(message);
        }
        SelfUpdateError(text)
    }

    /// The user rejected request `id`.
    pub async fn reject(
        &self,
        id: &str,
        note: Option<&str>,
    ) -> Result<UpdateRequest, SelfUpdateError> {
        let _guard = self.take_busy(id)?;
        let note = note.map(str::trim).filter(|note| !note.is_empty());
        let updated = self
            .store
            .update(id, |request| {
                if request.status != UpdateStatus::PendingApproval {
                    return false;
                }
                request.status = UpdateStatus::Rejected;
                request.message = note.map(str::to_owned);
                true
            })
            .map_err(|e| SelfUpdateError(format!("Could not store the decision: {e}")))?;
        let Some(request) = updated else {
            return Err(self.no_decision(id));
        };
        if self.work_belongs_to(id) {
            let _ = pipeline::remove_tree(&self.area.work()).await;
        }
        self.audit(
            &request,
            "self_update.reject",
            "deny",
            serde_json::json!({ "note": note }),
        )
        .await;
        let text = match note {
            Some(note) => format!("The user rejected the self-update: {note}"),
            None => "The user rejected the self-update.".to_owned(),
        };
        self.notify(&request, &text).await;
        Ok(request)
    }

    /// The user approved request `id`: installs the build and returns what the app must do to
    /// restart into it. The caller checked Touch ID when the request needs it.
    pub async fn approve(&self, id: &str) -> Result<RestartPlan, SelfUpdateError> {
        let _guard = self.take_busy(id)?;
        let claimed = self
            .store
            .update(id, |request| {
                if request.status != UpdateStatus::PendingApproval {
                    return false;
                }
                request.status = UpdateStatus::Installing;
                true
            })
            .map_err(|e| SelfUpdateError(format!("Could not store the decision: {e}")))?;
        let Some(request) = claimed else {
            return Err(self.no_decision(id));
        };
        self.changed.notify_waiters();

        match self.install(&request).await {
            Ok((plan, notes)) => {
                let message = (!notes.is_empty()).then(|| notes.join(" "));
                let request = self
                    .store
                    .update(id, |request| {
                        request.status = UpdateStatus::Installed;
                        request.message = message.clone();
                        true
                    })
                    .ok()
                    .flatten()
                    .unwrap_or(request);
                self.audit(
                    &request,
                    "self_update.approve",
                    "allow",
                    serde_json::json!({
                        "build_id": plan.new_build_id,
                        "previous_build_id": plan.previous_build_id,
                        "flags": request.flags.iter().map(|f| f.kind.clone()).collect::<Vec<_>>(),
                    }),
                )
                .await;
                let mut text = format!(
                    "The user approved the self-update. Build {} is installed and Bot Swarm \
                     restarts into it.",
                    plan.new_build_id
                );
                for note in &notes {
                    text.push(' ');
                    text.push_str(note);
                }
                self.notify(&request, &text).await;
                Ok(plan)
            }
            Err(reason) => {
                self.keep_log(id);
                if self.work_belongs_to(id) {
                    let _ = pipeline::remove_tree(&self.area.work()).await;
                }
                let request = self
                    .store
                    .update(id, |request| {
                        request.status = UpdateStatus::Failed;
                        request.message = Some(reason.clone());
                        true
                    })
                    .ok()
                    .flatten()
                    .unwrap_or(request);
                self.audit(
                    &request,
                    "self_update.install_failed",
                    "error",
                    serde_json::json!({ "reason": reason }),
                )
                .await;
                self.notify(
                    &request,
                    &format!(
                        "The user approved the self-update, but the install failed and nothing \
                         changed: {reason}"
                    ),
                )
                .await;
                refuse(format!("The install failed. Nothing changed. {reason}"))
            }
        }
    }

    /// Installs the build of `request`. Returns the restart plan and notes for the user.
    async fn install(&self, request: &UpdateRequest) -> Result<(RestartPlan, Vec<String>), String> {
        let env = self.env.clone()?;
        let host = self
            .host()
            .ok_or("the app does not run from a versioned install")?;
        let build_id = request.build_id.clone().ok_or("the request has no build")?;
        // The diff the user approved is against the build that ran at request time.
        if request.base_build_id.as_deref() != Some(host.running_build_id.as_str()) {
            return Err(format!(
                "the running build changed since the request (it was {}); ask for the \
                 self-update again",
                request.base_build_id.as_deref().unwrap_or("unknown")
            ));
        }
        let current = install::current_build(&host.install_root);
        if current.as_deref() != Some(host.running_build_id.as_str()) {
            return Err(format!(
                "another build was installed since this app started ({}); restart into it, \
                 then ask for the self-update again",
                current.as_deref().unwrap_or("unknown")
            ));
        }
        let built_app = self.area.work_out().join(pipeline::APP_BUNDLE_NAME);
        if !self.work_belongs_to(&request.id) || !built_app.is_dir() {
            return Err("the build of this request is no longer in the build area".to_owned());
        }

        let paths: Vec<&str> = request.files.iter().map(|f| f.path.as_str()).collect();
        if classify::touches_sandbox_guard(&paths) {
            tracing::info!(request = %request.id, "self-update changes sandbox code; running the sandbox tests");
            pipeline::run_sandbox_guard_tests(&env, &self.area)
                .await
                .map_err(|e| {
                    format!("{e}. The sandbox code of this update does not pass its own tests")
                })?;
        }

        // The user's signing identity, if one is set. The build had no key: Core signs the
        // approved build here, so the Keychain sees the same app after every update.
        let mut notes = Vec::new();
        if let Some(identity) = install::signing_identity(&self.bot_swarm_home) {
            match install::sign_bundle(&built_app, &identity).await {
                Ok(()) => {
                    tracing::info!(request = %request.id, "self-update build signed with the user's identity");
                }
                Err(reason) => {
                    tracing::warn!(request = %request.id, %reason, "could not sign the self-update build");
                    notes.push(format!(
                        "The build was not signed with your identity ({reason}). It keeps its \
                         ad-hoc signature, so the Keychain asks again."
                    ));
                }
            }
        }

        let new_app = install::install_bundle(&host, &built_app, &build_id)
            .map_err(|e| format!("could not install the app bundle: {e}"))?;
        install::switch_current(&host.install_root, &build_id)
            .map_err(|e| format!("could not make the new version current: {e}"))?;

        if let Err(reason) = merge_into_checkout(request).await {
            notes.push(format!(
                "The branch was not merged into your checkout ({reason}). Merge commit {} \
                 yourself.",
                &request.commit[..7]
            ));
        }
        if let Err(err) = pipeline::promote_work(&self.area).await {
            tracing::warn!(error = %err, "could not promote the self-update build area");
            let _ = pipeline::remove_tree(&self.area.work()).await;
        }

        let plan = RestartPlan {
            request_id: request.id.clone(),
            install_root: host.install_root.clone(),
            new_build_id: build_id,
            new_app,
            previous_build_id: host.running_build_id.clone(),
            previous_app: host.app_path(&host.running_build_id),
            health_marker: install::health_marker(&self.bot_swarm_home),
        };
        // An old marker must not make the new build look healthy.
        let _ = std::fs::remove_file(&plan.health_marker);
        let json = serde_json::to_vec_pretty(&plan).map_err(|e| e.to_string())?;
        if let Err(err) = store::write_atomic(&self.area.root().join(ACTIVATION_FILE), &json) {
            tracing::warn!(error = %err, "could not record the self-update activation");
        }
        Ok((plan, notes))
    }

    /// Call once when the app has started. It reports a self-update that was installed before
    /// the restart (the new build runs, or the app went back to the previous build), writes
    /// the health marker that the restart helper waits for, and closes requests that a
    /// stopped app left open.
    pub async fn confirm_startup(&self) -> Option<UpdateRequest> {
        // The app that built or installed them is gone.
        for request in self.store.list() {
            if matches!(
                request.status,
                UpdateStatus::Building | UpdateStatus::Installing
            ) {
                let _ = self.store.update(&request.id, |request| {
                    request.status = UpdateStatus::Failed;
                    request.message =
                        Some("Bot Swarm stopped before this self-update finished.".to_owned());
                    true
                });
            }
        }
        // A work area without a request that waits for approval is left over.
        let owner = std::fs::read_to_string(self.area.work().join(WORK_OWNER_FILE)).ok();
        let waiting = owner
            .as_deref()
            .and_then(|id| self.store.load(id.trim()))
            .is_some_and(|request| request.status == UpdateStatus::PendingApproval);
        if !waiting && self.area.work().exists() {
            let _ = pipeline::remove_tree(&self.area.work()).await;
        }

        let host = self.host()?;
        let activation = self.area.root().join(ACTIVATION_FILE);
        let plan: RestartPlan = serde_json::from_slice(&std::fs::read(&activation).ok()?).ok()?;
        let running = host.running_build_id.as_str();
        let (status, message, text) = if running == plan.new_build_id {
            if let Some(parent) = plan.health_marker.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(err) = std::fs::write(&plan.health_marker, &plan.new_build_id) {
                tracing::error!(error = %err, "could not write the self-update health marker");
            }
            (
                UpdateStatus::Active,
                None,
                format!(
                    "The self-update is live: Bot Swarm now runs build {}.",
                    plan.new_build_id
                ),
            )
        } else if running == plan.previous_build_id
            && install::current_build(&host.install_root).as_deref() == Some(running)
        {
            let message = format!(
                "Build {} did not start. Bot Swarm went back to build {}.",
                plan.new_build_id, plan.previous_build_id
            );
            (
                UpdateStatus::RolledBack,
                Some(message.clone()),
                format!("The self-update was rolled back. {message}"),
            )
        } else {
            // The restart has not happened yet (the user started this build by hand).
            return None;
        };
        let _ = std::fs::remove_file(&activation);
        let request = self
            .store
            .update(&plan.request_id, |request| {
                if request.status != UpdateStatus::Installed {
                    return false;
                }
                request.status = status;
                if message.is_some() {
                    request.message = message.clone();
                }
                true
            })
            .ok()
            .flatten()?;
        self.audit(
            &request,
            match status {
                UpdateStatus::Active => "self_update.active",
                _ => "self_update.rolled_back",
            },
            "info",
            serde_json::json!({ "running_build_id": running }),
        )
        .await;
        self.notify(&request, &text).await;
        self.changed.notify_waiters();
        Some(request)
    }

    /// What a Bot sees of `request`.
    pub fn bot_view(&self, request: &UpdateRequest) -> serde_json::Value {
        let (log_chars, next) = match request.status {
            UpdateStatus::Building => (
                1200,
                "Core builds the commit. Call self_update.status again (with wait_seconds) \
                 until the status changes.",
            ),
            UpdateStatus::BuildFailed => (
                8000,
                "Read message and log_tail. If the commit is at fault, fix it on your branch, \
                 commit, and call self_update.request again. If the machine is at fault (a \
                 program of the toolchain is missing or broken), you cannot fix it: tell the \
                 user what to repair. After the repair, call self_update.request with \
                 retry_request_id; this works from the chat too, after the task ended.",
            ),
            UpdateStatus::PendingApproval => (
                0,
                "The build passed and the user must decide. End your turn and tell the user \
                 that the update waits for approval in this chat (the approval panel above the \
                 message box). Do not poll.",
            ),
            UpdateStatus::Installing | UpdateStatus::Installed => (
                0,
                "The user approved. Bot Swarm installs the build and restarts.",
            ),
            UpdateStatus::Active => (0, "The update is live."),
            UpdateStatus::Rejected => (
                0,
                "The user rejected the update. Read `message` and ask the user what to change.",
            ),
            UpdateStatus::Superseded => (0, "A newer request replaced this one."),
            UpdateStatus::Failed => (
                4000,
                "The install failed and nothing changed. Read `message`.",
            ),
            UpdateStatus::RolledBack => (
                0,
                "The new build did not start and the previous build runs again. Find the \
                 cause before you ask again.",
            ),
        };
        let mut view = serde_json::json!({
            "request_id": request.id,
            "status": request.status,
            "summary": request.summary,
            "commit": request.commit,
            "branch": request.branch,
            "build_id": request.build_id,
            "build_seconds": request.build_seconds,
            "message": request.message,
            "changed_files": request.files.len(),
            "sensitive_areas": request.flags.iter().map(|f| f.title.clone()).collect::<Vec<_>>(),
            "warnings": request.warnings,
            "next": next,
        });
        if log_chars > 0 {
            view["log_tail"] = serde_json::Value::String(self.log_tail(&request.id, log_chars));
        }
        view
    }

    async fn audit(
        &self,
        request: &UpdateRequest,
        action: &str,
        decision: &str,
        mut details: serde_json::Value,
    ) {
        if let Some(map) = details.as_object_mut() {
            map.insert("request_id".to_owned(), request.id.clone().into());
            map.insert("commit".to_owned(), request.commit.clone().into());
            map.insert("session_id".to_owned(), request.session_id.clone().into());
        }
        let log = NewAuditLog {
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            actor: match action {
                "self_update.request" => request
                    .bot_id
                    .clone()
                    .unwrap_or_else(|| "unknown-bot".to_owned()),
                _ => "user".to_owned(),
            },
            action_kind: action.to_owned(),
            target: "bot-swarm".to_owned(),
            decision: decision.to_owned(),
            details,
        };
        if let Err(err) = self.db.audit().insert_audit_log(&log).await {
            tracing::warn!(error = %err, action, "could not write the self-update audit record");
        }
    }

    /// Tells the session that asked (and the session that started it) what happened.
    async fn notify(&self, request: &UpdateRequest, text: &str) {
        self.changed.notify_waiters();
        let sessions = [&request.session_id, &request.origin_session_id];
        for session in sessions.into_iter().flatten() {
            let session_id = SessionId::new(session.clone());
            let event = bs_storage::NewSessionEvent {
                session_id: session_id.clone(),
                seq: None,
                role: "system".to_owned(),
                payload: serde_json::json!({
                    "event": SELF_UPDATE_SESSION_EVENT,
                    "request_id": request.id,
                    "status": request.status,
                    "text": text,
                }),
                created_at_ms: chrono::Utc::now().timestamp_millis(),
            };
            if let Err(err) = self.db.sessions().append_session_event(&event).await {
                tracing::warn!(session = %session_id, error = %err, "could not record the self-update result in the session");
            }
            self.world_hub.emit_session_output(
                &session_id,
                &format!("notice-{}", ulid::Ulid::new().to_string().to_lowercase()),
                bs_proto::SessionOutputChannel::Assistant,
                text.to_owned(),
                false,
            );
        }
        self.wake_chat(request, text).await;
    }

    /// Wakes the chat that asked for `request` with a marked callback turn, when the outcome is
    /// one that nobody would read otherwise:
    ///
    /// - `active` and `rolled_back`: always (they come after a restart, when no turn waits).
    /// - `build_failed`, `rejected` and `failed`: only when the session that asked has ended.
    ///   A session that still runs reads `self_update.status` itself.
    ///
    /// The chat is the request's origin session, or the session that asked when that is a
    /// chat (a retry from the chat). A task session never gets a callback turn.
    async fn wake_chat(&self, request: &UpdateRequest, text: &str) {
        let always = matches!(
            request.status,
            UpdateStatus::Active | UpdateStatus::RolledBack
        );
        let if_ended = matches!(
            request.status,
            UpdateStatus::BuildFailed | UpdateStatus::Rejected | UpdateStatus::Failed
        );
        if !always && !if_ended {
            return;
        }
        let Some(scheduler) = self.scheduler() else {
            return;
        };
        if if_ended {
            if let Some(asker) = &request.session_id {
                let asker = SessionId::new(asker.clone());
                if let Ok(Some(record)) = self.db.sessions().get_session(&asker).await {
                    if !record.state.is_terminal() {
                        return;
                    }
                }
            }
        }
        let Some(chat) = request
            .origin_session_id
            .as_ref()
            .or(request.session_id.as_ref())
        else {
            return;
        };
        let chat = SessionId::new(chat.clone());
        let origin = ChatTurnOrigin::SelfUpdate {
            request_id: request.id.clone(),
        };
        match scheduler
            .deliver_notice_turn(&chat, origin, self_update_callback_prompt(request, text))
            .await
        {
            Ok(true) => {
                tracing::info!(request = %request.id, session = %chat, "self-update outcome sent to the chat")
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(request = %request.id, session = %chat, error = %err, "could not wake the chat with the self-update outcome")
            }
        }
    }
}

/// First words of the callback turn that tells a chat the outcome of its self-update.
pub const SELF_UPDATE_CALLBACK_MARKER: &str = "[Self-update]";

/// The marked message that wakes the chat with the outcome of `request` (`text` says what
/// happened).
pub fn self_update_callback_prompt(request: &UpdateRequest, text: &str) -> String {
    let status = serde_json::to_value(request.status)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{:?}", request.status));
    let next = match request.status {
        UpdateStatus::Active => "Tell the user that the change is live.",
        UpdateStatus::RolledBack => {
            "Tell the user. Find out why the new build did not start before you ask again."
        }
        UpdateStatus::BuildFailed => {
            "Read `self_update.status` for the message and the build log. Tell the user what \
             failed; fix the commit, or ask the user to repair the machine."
        }
        UpdateStatus::Rejected => "Tell the user, and ask what to change.",
        UpdateStatus::Failed => "Tell the user. Nothing changed.",
        _ => "Tell the user.",
    };
    let mut lines = vec![format!(
        "{SELF_UPDATE_CALLBACK_MARKER} Request `{}` is {status}: {}",
        request.id,
        text.trim()
    )];
    if let Some(summary) = request.summary.lines().find(|line| !line.trim().is_empty()) {
        let summary: String = summary.trim().chars().take(300).collect();
        lines.push(format!("Change: {summary}"));
    }
    if let Some(commit) = request.commit.get(..7) {
        lines.push(format!("Commit: `{commit}`"));
    }
    lines.push(format!(
        "This message is from Bot Swarm, not from the user. {next}"
    ));
    lines.join("\n")
}

/// Splits `text` at NUL bytes, without empty parts.
fn nul_parts(text: &str) -> impl Iterator<Item = &str> {
    text.split('\0').filter(|part| !part.is_empty())
}

fn commit_lines(log: &str) -> Vec<CommitLine> {
    log.lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(sha, subject)| CommitLine {
            sha: sha.to_owned(),
            subject: subject.to_owned(),
        })
        .collect()
}

/// Fills the change description of `request` (base commit, commits, files, flags, warnings)
/// and returns the full diff against the running build.
///
/// Git runs in the user's checkout, which shares its objects with the task worktree. The
/// repository's config is hostile input; [`pipeline::git`] is the hardened host git.
async fn describe_change(
    request: &mut UpdateRequest,
    host: &HostInstall,
) -> Result<String, String> {
    let repo = request.repo_root.clone();
    let commit = request.commit.clone();
    let running = pipeline::build_id_commit(&host.running_build_id);
    let mut base: Option<String> = None;
    if let Some((short, dirty)) = &running {
        let rev = format!("{short}^{{commit}}");
        base = pipeline::git(&repo, &["rev-parse", "--verify", "--quiet", rev.as_str()])
            .await
            .ok();
        if *dirty {
            request.warnings.push(
                "The running build was made from a checkout with uncommitted changes. They \
                 are in no commit: the diff cannot show them, and this update will not \
                 contain them."
                    .to_owned(),
            );
        }
    }
    let base = match base {
        Some(base) => base,
        None => {
            request.warnings.push(format!(
                "The commit of the running build ({}) is not in the repository. The diff is \
                 against the HEAD of your checkout instead.",
                host.running_build_id
            ));
            pipeline::git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"]).await?
        }
    };

    let range_add = format!("{base}..{commit}");
    let range_lost = format!("{commit}..{base}");
    let format = "--format=%h%x09%s";
    request.commits = commit_lines(
        &pipeline::git(
            &repo,
            &[
                "log",
                format,
                "--max-count",
                MAX_LISTED_COMMITS,
                range_add.as_str(),
            ],
        )
        .await?,
    );
    request.reverts = commit_lines(
        &pipeline::git(
            &repo,
            &[
                "log",
                format,
                "--max-count",
                MAX_LISTED_COMMITS,
                range_lost.as_str(),
            ],
        )
        .await?,
    );
    if !request.reverts.is_empty() {
        request.warnings.push(format!(
            "The running build has {} commit(s) that this update does not contain. Installing \
             it removes their changes from the app.",
            request.reverts.len()
        ));
    }

    // Renames are shown as a delete and an add, so both paths are classified.
    let status = pipeline::git(
        &repo,
        &[
            "diff",
            "--no-renames",
            "--name-status",
            "-z",
            base.as_str(),
            commit.as_str(),
        ],
    )
    .await?;
    let numstat = pipeline::git(
        &repo,
        &[
            "diff",
            "--no-renames",
            "--numstat",
            "-z",
            base.as_str(),
            commit.as_str(),
        ],
    )
    .await?;
    let counts: std::collections::HashMap<&str, (Option<u64>, Option<u64>)> = nul_parts(&numstat)
        .filter_map(|entry| {
            let mut fields = entry.splitn(3, '\t');
            let added = fields.next()?.parse().ok();
            let deleted = fields.next()?.parse().ok();
            Some((fields.next()?, (added, deleted)))
        })
        .collect();
    let mut parts = nul_parts(&status);
    while let (Some(letter), Some(path)) = (parts.next(), parts.next()) {
        let (additions, deletions) = counts.get(path).copied().unwrap_or((None, None));
        request.files.push(FileChange {
            path: path.to_owned(),
            status: letter.to_owned(),
            additions,
            deletions,
        });
    }
    let paths: Vec<&str> = request.files.iter().map(|f| f.path.as_str()).collect();
    request.flags = classify::classify(&paths);

    // The user's checkout: will the branch merge after the install?
    let head = pipeline::git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let behind = pipeline::git(
        &repo,
        &["rev-list", "--count", format!("{commit}..{head}").as_str()],
    )
    .await
    .ok()
    .and_then(|count| count.parse::<u64>().ok())
    .unwrap_or(0);
    if behind > 0 {
        request.warnings.push(format!(
            "Your checkout has {behind} commit(s) that this update does not contain. Bot \
             Swarm cannot merge the branch into your checkout after the install; you must \
             merge it yourself."
        ));
    }
    request.base_commit = Some(base.clone());

    let mut diff = pipeline::git(
        &repo,
        &["diff", "--no-renames", base.as_str(), commit.as_str()],
    )
    .await?;
    if diff.len() > MAX_STORED_DIFF_BYTES {
        let mut cut = MAX_STORED_DIFF_BYTES;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        diff.truncate(cut);
        diff.push_str("\n[the diff is longer; read it with git]\n");
    }
    Ok(diff)
}

/// Merges the approved commit into the user's checkout when that is a fast-forward of the
/// checked-out branch. Returns why not otherwise; the install does not depend on it.
async fn merge_into_checkout(request: &UpdateRequest) -> Result<(), String> {
    let repo = &request.repo_root;
    let head = pipeline::git(repo, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    if head == request.commit {
        return Ok(());
    }
    pipeline::git(
        repo,
        &["merge", "--ff-only", "--quiet", request.commit.as_str()],
    )
    .await
    .map(|_| ())
    .map_err(|err| {
        let line = err.lines().next().unwrap_or("git refused").to_owned();
        line.trim_end_matches('.').to_owned()
    })
}

/// Builds revision `rev` of `repo` in the build sandbox without a request and without an
/// install (`bot-swarm-daemon selfdev check`). With `promote`, the result becomes the trusted
/// build area, so the next self-update builds only what changed.
///
/// Returns the build and the path of the kept build log.
pub async fn check_commit(
    env: &BuildEnv,
    repo: &Path,
    rev: &str,
    profile: BuildProfile,
    promote: bool,
) -> Result<BuildOutcome, (BuildError, PathBuf)> {
    let area = BuildArea::new(&env.bot_swarm_home);
    let kept_log = area.root().join("check.log");
    let fail = |err: BuildError| (err, kept_log.clone());
    let store = RequestStore::new(area.requests());
    if let Some(open) = store.list().into_iter().find(|request| {
        matches!(
            request.status,
            UpdateStatus::Building | UpdateStatus::PendingApproval | UpdateStatus::Installing
        )
    }) {
        return Err(fail(BuildError::Setup(format!(
            "self-update {} is in progress; decide it in the app first",
            open.id
        ))));
    }
    let rev = format!("{rev}^{{commit}}");
    let sha = pipeline::git(repo, &["rev-parse", "--verify", rev.as_str()])
        .await
        .map_err(|e| fail(BuildError::Setup(e)))?;
    let result = async {
        pipeline::reset_work(&area).await?;
        pipeline::build(env, &area, repo, &sha, profile).await
    }
    .await;
    let _ = std::fs::copy(area.work_log(), &kept_log);
    match result {
        Ok(outcome) if promote => {
            pipeline::promote_work(&area)
                .await
                .map_err(|e| fail(BuildError::Setup(format!("could not keep the build: {e}"))))?;
            Ok(outcome)
        }
        Ok(outcome) => {
            let _ = pipeline::remove_tree(&area.work()).await;
            Ok(outcome)
        }
        Err(err) => {
            let _ = pipeline::remove_tree(&area.work()).await;
            Err(fail(err))
        }
    }
}
