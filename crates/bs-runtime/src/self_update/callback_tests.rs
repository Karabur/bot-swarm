//! The chat that asked for a self-update is woken with its outcome (a marked callback turn),
//! and a task session that still runs is not.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bs_core::{
    AllowAllV1PolicyGate, BoxFuture, CancellationToken, CoreError, RestartReason, SessionExecutor,
    SessionScheduler, SessionTurnContext, SessionTurnResult, WorldHub,
};
use bs_proto::{NodeId, SessionId, SessionKind, SessionState};
use bs_sandbox::{SandboxRunner, WorktreeManager};
use bs_storage::{SessionRecord, StorageDb};
use tempfile::TempDir;

use super::*;

/// Records the input of every turn and answers at once.
#[derive(Default)]
struct RecordingExecutor {
    inputs: Mutex<Vec<(SessionId, String)>>,
}

impl RecordingExecutor {
    fn inputs_of(&self, session: &SessionId) -> Vec<String> {
        self.inputs
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == session)
            .map(|(_, input)| input.clone())
            .collect()
    }
}

impl SessionExecutor for RecordingExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SessionTurnResult, CoreError>> {
        self.inputs
            .lock()
            .unwrap()
            .push((ctx.session_id.clone(), ctx.input_prompt.clone()));
        Box::pin(async { Ok(SessionTurnResult::completed("ok")) })
    }
}

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    db: StorageDb,
    service: Arc<SelfUpdateService>,
    /// Kept alive: the service holds it weakly.
    _scheduler: Arc<SessionScheduler>,
    executor: Arc<RecordingExecutor>,
    chat: SessionId,
    task: SessionId,
}

impl Fixture {
    async fn new(task_state: SessionState) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let db = StorageDb::open_and_migrate(root.join("state.db"))
            .await
            .unwrap();
        let node = NodeId::new("node_test");
        let hub = Arc::new(WorldHub::with_local_node_id(node.clone()));
        let config = RuntimeConfig {
            bot_swarm_home: root.join("home"),
            user_home: None,
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: "cli:claude".to_owned(),
            mcp_config_dir: root.join("mcp"),
            session_tmp_root: root.join("sess"),
        };
        let sandbox: Result<Arc<dyn SandboxRunner>, String> = Err("not in tests".to_owned());
        let service = SelfUpdateService::new(&config, &sandbox, db.clone(), Arc::clone(&hub));
        let executor = Arc::new(RecordingExecutor::default());
        let scheduler = Arc::new(SessionScheduler::new(
            node,
            db.clone(),
            hub,
            Arc::new(AllowAllV1PolicyGate::new(db.clone())),
            Arc::clone(&executor) as Arc<dyn SessionExecutor>,
            Arc::new(WorktreeManager::new()),
        ));
        service.attach_scheduler(&scheduler);
        let chat = scheduler
            .start_chat_session(None, None, None, "DM".to_owned(), None)
            .await
            .unwrap();
        let task = SessionId::new_ulid();
        db.sessions()
            .upsert_session(&SessionRecord {
                session_id: task.clone(),
                project_id: None,
                bot_id: None,
                kind: SessionKind::Task,
                channel_key: None,
                origin_session_id: Some(chat.clone()),
                title: "Self-update task".to_owned(),
                state: task_state,
                worktree_path: None,
                worktree_branch: None,
                trigger_provenance: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            })
            .await
            .unwrap();
        Self {
            _tmp: tmp,
            root,
            db,
            service,
            _scheduler: scheduler,
            executor,
            chat,
            task,
        }
    }

    fn request(&self, status: UpdateStatus) -> UpdateRequest {
        UpdateRequest {
            id: store::new_request_id(),
            created_at_ms: 1,
            updated_at_ms: 1,
            status,
            summary: "Tell a Bot about restarts\n\nMore text.".to_owned(),
            session_id: Some(self.task.to_string()),
            origin_session_id: Some(self.chat.to_string()),
            bot_id: Some("bot_main".to_owned()),
            project_id: None,
            repo_root: PathBuf::from("/repo"),
            branch: Some("bs/main/restarts".to_owned()),
            commit: "abcdef1".repeat(6),
            base_build_id: Some("build-old".to_owned()),
            base_commit: None,
            build_id: Some("build-new".to_owned()),
            commits: Vec::new(),
            reverts: Vec::new(),
            files: Vec::new(),
            flags: Vec::new(),
            warnings: Vec::new(),
            build_seconds: None,
            message: None,
        }
    }

    /// An installed request, and the activation record that the restart leaves.
    fn installed(&self) -> UpdateRequest {
        let request = self.request(UpdateStatus::Installed);
        self.service.store.save(&request).unwrap();
        let install_root = self.root.join("install");
        for build in ["build-old", "build-new"] {
            std::fs::create_dir_all(install_root.join(install::VERSIONS_DIR).join(build)).unwrap();
        }
        let plan = RestartPlan {
            request_id: request.id.clone(),
            install_root: install_root.clone(),
            new_build_id: "build-new".to_owned(),
            new_app: install_root.join("versions/build-new/Bot Swarm.app"),
            previous_build_id: "build-old".to_owned(),
            previous_app: install_root.join("versions/build-old/Bot Swarm.app"),
            health_marker: self.root.join("home/run/self-update-healthy"),
        };
        std::fs::create_dir_all(self.service.area.root()).unwrap();
        std::fs::write(
            self.service.area.root().join(ACTIVATION_FILE),
            serde_json::to_vec(&plan).unwrap(),
        )
        .unwrap();
        request
    }

    fn start_as(&self, running_build: &str) {
        let install_root = self.root.join("install");
        install::switch_current(&install_root, running_build).unwrap();
        self.service.attach_host(HostInstall {
            install_root,
            running_build_id: running_build.to_owned(),
            app_bundle_name: "Bot Swarm.app".to_owned(),
        });
    }

    /// The inputs of the chat's turns, once `count` of them ran (and a moment more, so an
    /// extra turn would show).
    async fn chat_inputs(&self, count: usize) -> Vec<String> {
        let wait_until = Instant::now() + Duration::from_secs(5);
        while self.executor.inputs_of(&self.chat).len() < count {
            assert!(Instant::now() < wait_until, "the chat was not woken");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.executor.inputs_of(&self.chat)
    }

    async fn pending_turns_of(&self, session: &SessionId) -> usize {
        self.db
            .sessions()
            .list_pending_chat_turns()
            .await
            .unwrap()
            .iter()
            .filter(|turn| &turn.session_id == session)
            .count()
    }
}

fn assert_marked(input: &str, request: &UpdateRequest, status: &str) {
    let head = format!(
        "{SELF_UPDATE_CALLBACK_MARKER} Request `{}` is {status}:",
        request.id
    );
    assert!(input.starts_with(&head), "{input}");
    assert!(
        input.contains("This message is from Bot Swarm, not from the user."),
        "{input}"
    );
    assert!(
        input.contains("Change: Tell a Bot about restarts"),
        "{input}"
    );
}

#[tokio::test]
async fn an_active_self_update_wakes_the_chat_once_and_not_the_task() {
    let fx = Fixture::new(SessionState::Thinking).await;
    let request = fx.installed();
    fx.start_as("build-new");
    assert_eq!(
        fx.service.restart_reason("build-new"),
        Some(RestartReason::SelfUpdateActive {
            request_id: request.id.clone()
        })
    );

    let confirmed = fx.service.confirm_startup().await.expect("confirmed");
    assert_eq!(confirmed.status, UpdateStatus::Active);

    let inputs = fx.chat_inputs(1).await;
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert_marked(&inputs[0], &request, "active");
    assert!(inputs[0].contains("build-new"), "{}", inputs[0]);
    assert!(fx.executor.inputs_of(&fx.task).is_empty());
    assert_eq!(fx.pending_turns_of(&fx.task).await, 0);
    // The activation is closed: a second start reports nothing and wakes nobody.
    assert!(fx.service.confirm_startup().await.is_none());
    assert_eq!(fx.service.restart_reason("build-new"), None);
    assert_eq!(fx.chat_inputs(1).await.len(), 1);
}

#[tokio::test]
async fn a_rolled_back_self_update_wakes_the_chat_once() {
    let fx = Fixture::new(SessionState::Completed).await;
    let request = fx.installed();
    fx.start_as("build-old");
    assert_eq!(
        fx.service.restart_reason("build-old"),
        Some(RestartReason::SelfUpdateRolledBack {
            request_id: request.id.clone(),
            failed_build_id: "build-new".to_owned(),
        })
    );

    let confirmed = fx.service.confirm_startup().await.expect("confirmed");
    assert_eq!(confirmed.status, UpdateStatus::RolledBack);

    let inputs = fx.chat_inputs(1).await;
    assert_eq!(inputs.len(), 1, "{inputs:?}");
    assert_marked(&inputs[0], &request, "rolled_back");
    assert!(inputs[0].contains("did not start"), "{}", inputs[0]);
    assert!(fx.executor.inputs_of(&fx.task).is_empty());
}

#[tokio::test]
async fn a_failure_wakes_the_chat_only_when_the_task_has_ended() {
    // The task still runs: it reads `self_update.status` itself.
    let running = Fixture::new(SessionState::Acting).await;
    let request = running.request(UpdateStatus::BuildFailed);
    running.service.notify(&request, "The build failed.").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(running.executor.inputs_of(&running.chat).is_empty());
    assert_eq!(running.pending_turns_of(&running.chat).await, 0);

    // The task ended: nobody would read the outcome, so the chat is woken.
    for status in [
        UpdateStatus::BuildFailed,
        UpdateStatus::Rejected,
        UpdateStatus::Failed,
    ] {
        let ended = Fixture::new(SessionState::Completed).await;
        let request = ended.request(status);
        ended.service.notify(&request, "It did not work.").await;
        let inputs = ended.chat_inputs(1).await;
        assert_eq!(inputs.len(), 1, "{status:?}: {inputs:?}");
        let name = serde_json::to_value(status).unwrap();
        assert_marked(&inputs[0], &request, name.as_str().unwrap());
    }

    // Statuses that need no callback wake nobody.
    let quiet = Fixture::new(SessionState::Completed).await;
    for status in [UpdateStatus::PendingApproval, UpdateStatus::Installed] {
        quiet
            .service
            .notify(&quiet.request(status), "Something happened.")
            .await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(quiet.executor.inputs_of(&quiet.chat).is_empty());
}

#[tokio::test]
async fn a_decision_on_a_closed_request_says_how_it_ended() {
    let fixture = Fixture::new(SessionState::Completed).await;
    let mut request = fixture.request(UpdateStatus::Failed);
    request.message = Some("sandbox tests failed.".to_owned());
    fixture.service.store.save(&request).unwrap();

    for refused in [
        fixture.service.approve(&request.id).await.err(),
        fixture.service.reject(&request.id, None).await.err(),
    ] {
        let text = refused
            .expect("a closed request takes no decision")
            .to_string();
        assert!(text.contains("the install failed"), "{text}");
        assert!(text.contains("sandbox tests failed."), "{text}");
    }
    assert_eq!(
        fixture.service.get(&request.id).unwrap().status,
        UpdateStatus::Failed
    );
}
