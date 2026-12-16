//! End-to-end tests of deterministic workflow runs in the production runtime (`T5.3`): real
//! `SessionScheduler` + `WorldHub` + SQLite + `WorkflowSessionExecutor`. Agent steps go to a
//! scripted fake `AgentRunner`; `exec` steps run through `DirectUnsandboxedTestRunner`.

use anyhow::{anyhow, Context, Result};
use bs_core::{AllowAllV1PolicyGate, BackgroundSessionRequest, SessionScheduler, WorldHub};
use bs_harnesses::{
    AgentRunner, BoxFuture, CancellationToken, HarnessEvent, TurnOutcome, TurnRequest,
};
use bs_mcp::{dispatch_tool_call, CallToolParams, CallToolResult, McpContent, McpSessionPrincipal};
use bs_proto::{
    BotId, BotManifest, DagStepStatus, NodeId, PolicyGate, SessionId, SessionKind, SessionState,
    TriggerProvenance, WorldDelta,
};
use bs_runtime::providers::SECRET_CLAUDE_OAUTH;
use bs_runtime::{
    AgentRuntime, ProviderAuth, ProviderAuthConfig, RuntimeConfig, RuntimeDeps, SandboxChoice,
    WorkflowRunRequest,
};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{AppPaths, BotRecord, ConfigTrustVerifier, StorageDb, StoredTrustStatus};
use bs_vault::{InMemorySecretStore, SecretScrubber, SecretStore};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use zeroize::Zeroizing;

const BOT: &str = "bot_main";
const WAIT: Duration = Duration::from_secs(15);
const TEST_TOKEN: &str = "sk-ant-oat01-TESTtoken_0123456789abcdefghijklmnopqrstuv";

type RunFn =
    dyn Fn(TurnRequest) -> BoxFuture<'static, bs_harnesses::Result<TurnOutcome>> + Send + Sync;

/// Fake [`AgentRunner`]: records every prompt and answers with a closure.
struct ScriptedRunner {
    prompts: Mutex<Vec<String>>,
    run: Box<RunFn>,
}

impl ScriptedRunner {
    fn new(run: Box<RunFn>) -> Arc<Self> {
        Arc::new(Self {
            prompts: Mutex::new(Vec::new()),
            run,
        })
    }

    /// Answers every prompt with `answer(prompt)`.
    fn answering(answer: fn(&str) -> String) -> Arc<Self> {
        Self::new(Box::new(move |req| {
            let text = answer(&req.prompt);
            Box::pin(async move { Ok(outcome(text)) })
        }))
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl AgentRunner for ScriptedRunner {
    fn run_turn<'a>(
        &'a self,
        req: TurnRequest,
        _events_tx: mpsc::Sender<HarnessEvent>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, bs_harnesses::Result<TurnOutcome>> {
        self.prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.prompt.clone());
        (self.run)(req)
    }
}

fn outcome(text: String) -> TurnOutcome {
    TurnOutcome {
        final_message: text,
        external_session_id: None,
        tool_calls_executed: 0,
        cancelled: false,
    }
}

/// One node: runtime + scheduler on a state directory. Several `Env`s on the same `root`
/// model a restart.
struct Env {
    paths: AppPaths,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    scheduler: Arc<SessionScheduler>,
    runtime: AgentRuntime,
}

/// Creates the state database with one trusted Bot.
async fn setup_node(root: &Path) -> Result<()> {
    let paths = AppPaths::new(root.join("bshome"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let bot_workspace = paths.bots_dir().join("main");
    std::fs::create_dir_all(&bot_workspace)?;
    let manifest = BotManifest {
        id: Some(BotId::new(BOT)),
        name: "Main".to_owned(),
        role: Some("Coordinator".to_owned()),
        harness: "cli:claude".to_owned(),
        max_concurrent_sessions: 2,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    };
    let bot_toml = bot_workspace.join("bot.toml");
    std::fs::write(&bot_toml, toml::to_string(&manifest)?)?;
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id: BotId::new(BOT),
            workspace_path: bot_workspace.to_string_lossy().into_owned(),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    Ok(())
}

/// Starts a node on `root` (created by [`setup_node`]). Startup recovery runs here.
async fn start_node(root: &Path, runner: Arc<dyn AgentRunner>, with_mcp: bool) -> Result<Env> {
    let paths = AppPaths::new(root.join("bshome"));
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    world_hub.hydrate_from_storage(&db).await?;
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let store = Arc::new(InMemorySecretStore::new());
    store.put_secret(SECRET_CLAUDE_OAUTH, Zeroizing::new(TEST_TOKEN.to_owned()))?;
    let providers = Arc::new(ProviderAuth::new(
        ProviderAuthConfig::new(paths.home_dir(), Vec::new()),
        store as Arc<dyn SecretStore>,
    ));
    let config = RuntimeConfig {
        bot_swarm_home: paths.home_dir().to_path_buf(),
        user_home: Some(root.join("home")),
        mcp_socket_path: with_mcp.then(|| root.join("mcp.sock")),
        bot_swarm_bin: PathBuf::from("/bin/echo"),
        search_path: Vec::new(),
        default_harness: "cli:claude".to_owned(),
        mcp_config_dir: root.join("mcpcfg"),
        session_tmp_root: root.join("sess"),
    };
    let runtime = AgentRuntime::new(
        config,
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(&world_hub),
            policy_gate: Arc::clone(&policy_gate),
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            api: None,
            runner_override: Some(runner),
            providers: Some(providers),
        },
    );
    let scheduler = Arc::new(SessionScheduler::new(
        node_id,
        db.clone(),
        Arc::clone(&world_hub),
        policy_gate,
        runtime.executor(),
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));
    for bot in db.bots().list_all_bots().await? {
        scheduler.register_bot(
            bot.scope_project_id,
            bot.bot_id,
            bot.manifest,
            Some(PathBuf::from(bot.workspace_path)),
        );
    }
    Ok(Env {
        paths,
        db,
        world_hub,
        scheduler,
        runtime,
    })
}

impl Env {
    fn write_global_workflow(&self, file: &str, yaml: &str) -> Result<()> {
        let dir = self.paths.home_dir().join("workflows");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(file), yaml)?;
        Ok(())
    }

    /// Journal rows of the session's run: `(step_id, iteration) -> status`.
    async fn journal(&self, session_id: &SessionId) -> Result<BTreeMap<(String, i64), String>> {
        let runs = self
            .db
            .workflows()
            .list_workflow_runs_for_session(session_id)
            .await?;
        let run = runs.last().context("no workflow run for the session")?;
        Ok(self
            .db
            .workflows()
            .list_workflow_steps(&run.run_id)
            .await?
            .into_iter()
            .map(|s| ((s.step_id, s.iteration), s.status))
            .collect())
    }

    async fn run_status(&self, session_id: &SessionId) -> Result<String> {
        let runs = self
            .db
            .workflows()
            .list_workflow_runs_for_session(session_id)
            .await?;
        Ok(runs.last().context("no workflow run")?.status.clone())
    }

    fn dag(&self, session_id: &SessionId) -> Result<(BTreeMap<String, DagStepStatus>, f32)> {
        let snapshot = self.world_hub.snapshot();
        let session = snapshot
            .sessions
            .iter()
            .find(|s| &s.id == session_id)
            .context("session not in the World Graph")?;
        let steps = session
            .dag_steps
            .iter()
            .map(|s| (s.step_id.clone(), s.status))
            .collect();
        Ok((steps, session.progress.unwrap_or_default()))
    }
}

/// Waits for the end of `session_id`'s turn: `(final state, output)`.
async fn finished(
    rx: &mut broadcast::Receiver<WorldDelta>,
    session_id: &SessionId,
) -> Result<(SessionState, String)> {
    tokio::time::timeout(WAIT, async {
        loop {
            match rx.recv().await {
                Ok(WorldDelta::SessionTurnFinished {
                    session_id: sid,
                    final_state,
                    output_text,
                    ..
                }) if &sid == session_id => return Ok((final_state, output_text)),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(err) => return Err(anyhow!("delta stream: {err}")),
            }
        }
    })
    .await
    .map_err(|_| anyhow!("timed out waiting for {session_id}"))?
}

const TRIAGE: &str = r#"
id: triage
name: Triage
description: Classify a report and file it.
inputs:
  - name: prompt
    label: Report
    kind: prompt
    required: true
steps:
  - type: agent_prompt
    id: classify
    title: Classify
    prompt_template: "Classify: {{inputs.prompt}}"
    output_var: verdict
  - type: condition
    id: route
    title: Bug or note
    expr: { op: contains, haystack: "{{vars.verdict}}", needle: "bug" }
    then_steps:
      - type: exec
        id: file_bug
        title: File bug
        program: echo
        args: ["bug-{{inputs.prompt}}"]
    else_steps:
      - type: exec
        id: file_note
        title: File note
        program: echo
        args: ["note-{{inputs.prompt}}"]
  - type: agent_prompt
    id: summarize
    title: Summarize
    prompt_template: "Summarize {{steps.file_bug.stdout}}"
"#;

fn triage_answer(prompt: &str) -> String {
    if prompt.starts_with("Classify") {
        "this is a bug".to_owned()
    } else {
        format!("summary of [{}]", prompt.trim())
    }
}

/// agent step → condition (then branch: exec) → agent step, through the scheduler lane.
#[tokio::test]
async fn three_step_workflow_with_condition_runs_end_to_end() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    setup_node(tmp.path()).await?;
    let runner = ScriptedRunner::answering(triage_answer);
    let env = start_node(
        tmp.path(),
        Arc::clone(&runner) as Arc<dyn AgentRunner>,
        false,
    )
    .await?;
    env.runtime.start(&env.scheduler, None, None).await?;
    env.write_global_workflow("triage.yaml", TRIAGE)?;
    let mut rx = env.world_hub.subscribe();

    let mut req = WorkflowRunRequest::new("triage");
    req.bot_id = Some(BotId::new(BOT));
    req.inputs = serde_json::json!({ "prompt": "crash" });
    let started = env.runtime.start_workflow_run(req).await?;
    assert_eq!(started.title, "Workflow: Triage");

    let (state, output) = finished(&mut rx, &started.session_id).await?;
    assert_eq!(state, SessionState::Completed, "{output}");
    // The session's answer is the last agent step's answer.
    assert_eq!(output, "summary of [Summarize bug-crash]");
    assert_eq!(
        runner.prompts(),
        vec![
            "Classify: crash".to_owned(),
            "Summarize bug-crash\n".to_owned()
        ]
    );

    let journal = env.journal(&started.session_id).await?;
    let ran: Vec<&str> = journal.keys().map(|(id, _)| id.as_str()).collect();
    assert!(
        ran.contains(&"classify") && ran.contains(&"file_bug"),
        "{journal:?}"
    );
    assert!(ran.contains(&"summarize"), "{journal:?}");
    assert!(
        !ran.contains(&"file_note"),
        "else branch must not run: {journal:?}"
    );
    assert_eq!(env.run_status(&started.session_id).await?, "completed");

    // The World Graph shows the finished DAG: the branch not taken is skipped.
    let (dag, progress) = env.dag(&started.session_id)?;
    assert_eq!(dag.get("classify"), Some(&DagStepStatus::Completed));
    assert_eq!(dag.get("file_bug"), Some(&DagStepStatus::Completed));
    assert_eq!(dag.get("file_note"), Some(&DagStepStatus::Skipped));
    assert_eq!(dag.get("summarize"), Some(&DagStepStatus::Completed));
    assert!((progress - 1.0).abs() < f32::EPSILON, "progress {progress}");
    Ok(())
}

/// A restart in the middle of a run resumes after the last completed step: the first `exec`
/// step does not run again.
#[tokio::test]
async fn workflow_resumes_from_checkpoint_after_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    setup_node(tmp.path()).await?;
    let counter = tmp.path().join("counter.txt");
    let workflow = format!(
        r#"
id: report
name: Report
steps:
  - type: exec
    id: prepare
    title: Prepare
    program: sh
    args: ["-c", "echo ran >> '{}'"]
  - type: agent_prompt
    id: write
    title: Write
    prompt_template: "Write the report"
  - type: exec
    id: publish
    title: Publish
    program: echo
    args: ["published"]
"#,
        counter.display()
    );

    // First node: the agent step never returns, and the process "dies" in the middle of it.
    // It runs on its own Tokio runtime, which is shut down without running any more of its
    // code (like a killed process): its run lease stays in the journal until it expires.
    let root = tmp.path().to_path_buf();
    let counter_path = counter.clone();
    let workflow_text = workflow.clone();
    let (started, before) = std::thread::spawn(move || -> Result<_> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let out = rt.block_on(async move {
            let started_tx = Arc::new(tokio::sync::Notify::new());
            let hang = {
                let started_tx = Arc::clone(&started_tx);
                ScriptedRunner::new(Box::new(move |_req| {
                    started_tx.notify_one();
                    Box::pin(std::future::pending())
                }))
            };
            let first = start_node(&root, hang as Arc<dyn AgentRunner>, false).await?;
            first
                .runtime
                .set_workflow_lease_ttl_for_tests(Duration::from_millis(600));
            first.runtime.start(&first.scheduler, None, None).await?;
            first.write_global_workflow("report.yaml", &workflow_text)?;
            let mut req = WorkflowRunRequest::new("report");
            req.bot_id = Some(BotId::new(BOT));
            let started = first.runtime.start_workflow_run(req).await?;
            tokio::time::timeout(WAIT, started_tx.notified())
                .await
                .map_err(|_| anyhow!("the agent step did not start"))?;
            assert_eq!(std::fs::read_to_string(&counter_path)?.lines().count(), 1);
            let before = first.journal(&started.session_id).await?;
            Ok::<_, anyhow::Error>((started, before))
        });
        rt.shutdown_background();
        out
    })
    .join()
    .map_err(|_| anyhow!("first node thread panicked"))??;
    assert_eq!(
        before.get(&("prepare".to_owned(), 0)).map(String::as_str),
        Some("completed"),
        "{before:?}"
    );
    assert_eq!(
        before.get(&("write".to_owned(), 0)).map(String::as_str),
        Some("running"),
        "{before:?}"
    );

    // Second node on the same state directory: startup recovery requeues the session and the
    // executor takes the run once the dead node's lease expired. The agent step started but
    // has no result, and an agent turn is not idempotent, so it is not run again by itself:
    // the run waits for the user (review-3 P2).
    let runner = ScriptedRunner::answering(|_| "the report".to_owned());
    let second = start_node(
        tmp.path(),
        Arc::clone(&runner) as Arc<dyn AgentRunner>,
        false,
    )
    .await?;
    second
        .runtime
        .set_workflow_lease_ttl_for_tests(Duration::from_millis(600));
    let mut rx = second.world_hub.subscribe();
    let report = second.runtime.start(&second.scheduler, None, None).await?;
    assert_eq!(report.requeued, vec![started.session_id.clone()]);

    let (state, output) = finished(&mut rx, &started.session_id).await?;
    assert_eq!(state, SessionState::WaitingInput, "{output}");
    assert!(output.contains("no recorded result"), "{output}");
    assert!(runner.prompts().is_empty());
    let waiting = bs_runtime::list_waiting_approvals(&second.db).await?;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].step_id, "write");

    // The user approves a re-run: the agent step runs once more and the run finishes.
    bs_runtime::resolve_workflow_approval(
        &second.scheduler,
        &second.db,
        &started.session_id,
        "write",
        true,
    )
    .await?;
    let (state, output) = finished(&mut rx, &started.session_id).await?;
    assert_eq!(state, SessionState::Completed, "{output}");
    assert_eq!(output, "the report");
    assert_eq!(runner.prompts(), vec!["Write the report".to_owned()]);
    // `prepare` ran once in total.
    assert_eq!(std::fs::read_to_string(&counter)?.lines().count(), 1);
    let journal = second.journal(&started.session_id).await?;
    assert_eq!(
        journal.get(&("publish".to_owned(), 0)).map(String::as_str),
        Some("completed"),
        "{journal:?}"
    );
    assert_eq!(second.run_status(&started.session_id).await?, "completed");
    Ok(())
}

fn tool_json(res: &CallToolResult) -> Result<serde_json::Value> {
    let text = res
        .content
        .iter()
        .map(|c| match c {
            McpContent::Text { text } => text.as_str(),
        })
        .collect::<String>();
    serde_json::from_str(&text).with_context(|| format!("tool result is not JSON: {text}"))
}

/// `workflow.list` shows the workflows and broken files; `workflow.run` starts a run on the
/// caller's Bot from its chat session, and refuses other session kinds.
#[tokio::test]
async fn mcp_workflow_list_and_run() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    setup_node(tmp.path()).await?;
    let runner = ScriptedRunner::answering(triage_answer);
    let env = start_node(tmp.path(), runner as Arc<dyn AgentRunner>, false).await?;
    env.runtime.start(&env.scheduler, None, None).await?;
    env.write_global_workflow("triage.yaml", TRIAGE)?;
    env.write_global_workflow("broken.yaml", "id: broken\nsteps: [")?;

    let chat = env
        .scheduler
        .start_chat_session(
            None,
            Some(BotId::new(BOT)),
            None,
            "Chat".to_owned(),
            Some(TriggerProvenance::UserInteractive),
        )
        .await?;
    let backend = env.runtime.mcp_backend();
    let policy = AllowAllV1PolicyGate::new(env.db.clone());
    let principal = McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: None,
        bot_id: Some(BotId::new(BOT)),
        session_id: chat.clone(),
        session_kind: SessionKind::Chat,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    };
    let call = |name: &str, args: serde_json::Value| CallToolParams {
        name: name.to_owned(),
        arguments: args,
        meta: None,
    };

    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call("workflow.list", serde_json::json!({})),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");
    let listed = tool_json(&res)?;
    let workflows = listed["workflows"].as_array().context("workflows")?;
    assert_eq!(workflows.len(), 1, "{listed}");
    assert_eq!(workflows[0]["id"], "triage");
    assert_eq!(workflows[0]["inputs"][0]["name"], "prompt");
    let errors = listed["load_errors"].as_array().context("load_errors")?;
    assert_eq!(errors.len(), 1, "{listed}");
    assert!(errors[0]["file"]
        .as_str()
        .unwrap_or("")
        .ends_with("broken.yaml"));

    // A missing required input is refused before any session starts.
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "workflow.run",
            serde_json::json!({ "workflow_id": "triage" }),
        ),
    )
    .await?;
    assert!(res.is_error, "{res:?}");

    let mut rx = env.world_hub.subscribe();
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &principal,
        call(
            "workflow.run",
            serde_json::json!({ "workflow_id": "triage", "inputs": { "prompt": "crash" } }),
        ),
    )
    .await?;
    assert!(!res.is_error, "{res:?}");
    let run = tool_json(&res)?;
    let task: SessionId =
        serde_json::from_value(run["task_session_id"].clone()).context("task_session_id")?;
    let (state, output) = finished(&mut rx, &task).await?;
    assert_eq!(state, SessionState::Completed, "{output}");
    let record = env
        .db
        .sessions()
        .get_session(&task)
        .await?
        .context("task session")?;
    assert_eq!(record.kind, SessionKind::Task);
    assert_eq!(record.bot_id, Some(BotId::new(BOT)));
    assert_eq!(record.origin_session_id, Some(chat.clone()));

    // Only a chat session may start a run.
    let task_principal = McpSessionPrincipal {
        session_id: task,
        session_kind: SessionKind::Task,
        ..principal.clone()
    };
    let res = dispatch_tool_call(
        backend.as_ref(),
        &policy,
        &task_principal,
        call(
            "workflow.run",
            serde_json::json!({ "workflow_id": "triage", "inputs": { "prompt": "x" } }),
        ),
    )
    .await?;
    assert!(res.is_error, "{res:?}");
    Ok(())
}

/// A session queued with a `workflow_id` and a JSON seed prompt (what a `[[triggers]]` workflow
/// action queues) runs the workflow with that prompt as its inputs.
#[tokio::test]
async fn triggered_workflow_session_uses_seed_inputs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    setup_node(tmp.path()).await?;
    let runner = ScriptedRunner::answering(|p| format!("echo: {p}"));
    let env = start_node(tmp.path(), runner as Arc<dyn AgentRunner>, false).await?;
    env.runtime.start(&env.scheduler, None, None).await?;
    env.write_global_workflow(
        "notify.yaml",
        r#"
id: notify
name: Notify
inputs:
  - name: level
    label: Level
    kind: text
    required: true
steps:
  - type: agent_prompt
    id: tell
    title: Tell
    prompt_template: "Level {{inputs.level}} for PR {{inputs.trigger_event.pr}}"
"#,
    )?;
    let mut rx = env.world_hub.subscribe();
    let session_id = env
        .scheduler
        .start_background_session(BackgroundSessionRequest {
            project_id: None,
            bot_id: Some(BotId::new(BOT)),
            kind: SessionKind::Automation,
            title: "Scheduled".to_owned(),
            prompt: serde_json::json!({
                "level": "high",
                "trigger_event": { "pr": 7 },
                "prompt": "Execute workflow `notify`",
            })
            .to_string(),
            distilled_brief: None,
            context_refs: Vec::new(),
            workflow_id: Some("notify".to_owned()),
            isolate_worktree: false,
            trigger_provenance: Some(TriggerProvenance::Timer),
        })
        .await?;
    let (state, output) = finished(&mut rx, &session_id).await?;
    assert_eq!(state, SessionState::Completed, "{output}");
    assert_eq!(output, "echo: Level high for PR 7");
    Ok(())
}

/// A `human_approval` step leaves the session `WaitingInput`; approving it puts the session back
/// on its lane and the run finishes without running the earlier step again.
#[tokio::test]
async fn approval_step_pauses_and_resumes_the_run() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    setup_node(tmp.path()).await?;
    let runner = ScriptedRunner::answering(|p| format!("done: {p}"));
    let env = start_node(
        tmp.path(),
        Arc::clone(&runner) as Arc<dyn AgentRunner>,
        false,
    )
    .await?;
    env.runtime.start(&env.scheduler, None, None).await?;
    env.write_global_workflow(
        "deploy.yaml",
        r#"
id: deploy
name: Deploy
steps:
  - type: agent_prompt
    id: plan
    title: Plan
    prompt_template: "Plan the deploy"
  - type: human_approval
    id: gate
    prompt_template: "Deploy now?"
  - type: agent_prompt
    id: ship
    title: Ship
    prompt_template: "Ship it"
"#,
    )?;
    let mut rx = env.world_hub.subscribe();
    let mut req = WorkflowRunRequest::new("deploy");
    req.bot_id = Some(BotId::new(BOT));
    let started = env.runtime.start_workflow_run(req).await?;

    let (state, output) = finished(&mut rx, &started.session_id).await?;
    assert_eq!(state, SessionState::WaitingInput, "{output}");
    assert!(output.contains("Deploy now?"), "{output}");
    assert_eq!(env.run_status(&started.session_id).await?, "waiting_input");

    // The trusted approval list shows the paused step with its question.
    let waiting = bs_runtime::list_waiting_approvals(&env.db).await?;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].session_id, started.session_id);
    assert_eq!(waiting[0].step_id, "gate");
    assert_eq!(waiting[0].workflow_id, "deploy");
    assert_eq!(waiting[0].prompt, "Deploy now?");
    assert_eq!(waiting[0].bot_id, Some(BotId::new(BOT)));

    // A wrong step id is refused.
    assert!(bs_runtime::resolve_workflow_approval(
        &env.scheduler,
        &env.db,
        &started.session_id,
        "plan",
        true
    )
    .await
    .is_err());

    // Two answers at once (double click, two devices): one wins, the step runs once.
    let (first, second) = tokio::join!(
        bs_runtime::resolve_workflow_approval(
            &env.scheduler,
            &env.db,
            &started.session_id,
            "gate",
            true,
        ),
        bs_runtime::resolve_workflow_approval(
            &env.scheduler,
            &env.db,
            &started.session_id,
            "gate",
            false,
        )
    );
    assert!(first.is_ok() != second.is_ok(), "{first:?} {second:?}");
    let run_id = first?;
    assert_eq!(run_id, started.run_id);
    let (state, output) = finished(&mut rx, &started.session_id).await?;
    assert_eq!(state, SessionState::Completed, "{output}");
    assert_eq!(output, "done: Ship it");
    assert!(bs_runtime::list_waiting_approvals(&env.db)
        .await?
        .is_empty());
    assert_eq!(
        runner.prompts(),
        vec!["Plan the deploy".to_owned(), "Ship it".to_owned()]
    );
    Ok(())
}
