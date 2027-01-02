//! Core MCP tools from the Bot tool review, through the production backend: `session.get`,
//! `session.cancel` on an ended session (F1), short group chat topics (F3),
//! `group_chat.list_channels`, replies, `memory.delete`, `workflow.get` / `workflow.delete` /
//! `workflow.run_status`, `package.list`, `access.request_list`, `bot.create`, and the
//! coordinator's `bot.delegate_task` and wider reads. Every tool is checked against the cases it
//! must refuse: other Bots, other Projects, paths outside its folder, more privileges.

use anyhow::{anyhow, Result};
use bs_core::{AllowAllV1PolicyGate, ApprovalGate, SessionScheduler, WorldHub};
use bs_mcp::{dispatch_tool_call, CallToolParams, CallToolResult, McpContent, McpSessionPrincipal};
use bs_plugins::OverlayResolver;
use bs_proto::{
    BotId, BotManifest, HlcTimestamp, NodeId, ProjectId, ProjectManifest, SessionId, SessionKind,
    SessionState, TriggerProvenance, WorkflowRunId,
};
use bs_runtime::{AgentRuntime, RuntimeConfig, RuntimeDeps, SandboxChoice};
use bs_sandbox::DirectUnsandboxedTestRunner;
use bs_storage::{
    AppPaths, BotRecord, GroupMessageRecord, NewAccessRequest, NewSessionEvent, ProjectRecord,
    SessionRecord, StorageDb, StoredTrustStatus, WorkflowRunRecord, WorkflowStepRecord,
};
use bs_vault::SecretScrubber;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

const MAIN: &str = "bot_main";
const OTHER: &str = "bot_other";
const PROJECT_BOT: &str = "bot_p";
const PROJECT: &str = "proj_a";

struct Env {
    _tmp: tempfile::TempDir,
    paths: AppPaths,
    db: StorageDb,
    runtime: AgentRuntime,
    scheduler: Arc<SessionScheduler>,
    main_ws: PathBuf,
    other_ws: PathBuf,
    anchor: PathBuf,
}

async fn add_bot(db: &StorageDb, ws: &PathBuf, id: &str, project: Option<&str>) -> Result<()> {
    std::fs::create_dir_all(ws)?;
    let manifest: BotManifest = toml::from_str(&format!(
        "id = \"{id}\"\nname = \"{id}\"\nharness = \"cli:claude\"\n"
    ))?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: project.map(ProjectId::new),
            bot_id: BotId::new(id),
            workspace_path: ws.to_string_lossy().into_owned(),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    Ok(())
}

async fn start() -> Result<Env> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let main_ws = paths.bots_dir().join("main");
    let other_ws = paths.bots_dir().join("other");
    add_bot(&db, &main_ws, MAIN, None).await?;
    add_bot(&db, &other_ws, OTHER, None).await?;
    add_bot(&db, &paths.bots_dir().join("p"), PROJECT_BOT, Some(PROJECT)).await?;
    add_bot(&db, &paths.bots_dir().join("p2"), "bot_p2", Some(PROJECT)).await?;

    let repo = tmp.path().join("repo");
    let anchor = repo.join(".bot-swarm");
    std::fs::create_dir_all(&anchor)?;
    let manifest: ProjectManifest =
        toml::from_str(&format!("project_id = \"{PROJECT}\"\nname = \"A\"\n"))?;
    db.projects()
        .upsert_project(&ProjectRecord {
            project_id: ProjectId::new(PROJECT),
            name: "A".to_owned(),
            anchor_path: anchor.to_string_lossy().into_owned(),
            repo_path: Some(repo.to_string_lossy().into_owned()),
            manifest,
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;

    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    let policy_gate: Arc<dyn bs_proto::PolicyGate> =
        Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let runtime = AgentRuntime::new(
        RuntimeConfig {
            bot_swarm_home: paths.home_dir().to_path_buf(),
            user_home: Some(tmp.path().join("home")),
            mcp_socket_path: None,
            bot_swarm_bin: PathBuf::from("/bin/echo"),
            search_path: Vec::new(),
            default_harness: "cli:claude".to_owned(),
            mcp_config_dir: tmp.path().join("mcpcfg"),
            session_tmp_root: tmp.path().join("sess"),
        },
        RuntimeDeps {
            node_id: node_id.clone(),
            db: db.clone(),
            world_hub: Arc::clone(&world_hub),
            policy_gate: Arc::clone(&policy_gate),
            scrubber: Arc::new(|| Arc::new(SecretScrubber::empty())),
            sandbox: SandboxChoice::Runner(Arc::new(DirectUnsandboxedTestRunner::new_for_tests())),
            api: None,
            runner_override: None,
            providers: None,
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
    let gate = Arc::new(ApprovalGate::new(
        db.clone(),
        Arc::clone(&world_hub),
        OverlayResolver::from_app_paths(&paths),
    ));
    runtime.start(&scheduler, None, Some(gate)).await?;
    Ok(Env {
        _tmp: tmp,
        paths,
        db,
        runtime,
        scheduler,
        main_ws,
        other_ws,
        anchor,
    })
}

fn principal(bot: Option<&str>, project: Option<&str>) -> McpSessionPrincipal {
    McpSessionPrincipal {
        node_id: NodeId::new("node_test"),
        project_id: project.map(ProjectId::new),
        bot_id: bot.map(BotId::new),
        session_id: SessionId::new_ulid(),
        session_kind: SessionKind::Chat,
        trigger_provenance: TriggerProvenance::UserInteractive,
        subagent_id: None,
        coordinator: false,
    }
}

async fn call(
    env: &Env,
    p: &McpSessionPrincipal,
    tool: &str,
    args: Value,
) -> Result<CallToolResult> {
    let backend = env.runtime.mcp_backend();
    let policy = AllowAllV1PolicyGate::new(env.db.clone());
    Ok(dispatch_tool_call(
        backend.as_ref(),
        &policy,
        p,
        CallToolParams {
            name: tool.to_owned(),
            arguments: args,
            meta: None,
        },
    )
    .await?)
}

fn text_of(res: &CallToolResult) -> String {
    res.content
        .iter()
        .map(|item| match item {
            McpContent::Text { text } => text.as_str(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn ok(env: &Env, p: &McpSessionPrincipal, tool: &str, args: Value) -> Result<Value> {
    let res = call(env, p, tool, args).await?;
    if res.is_error {
        return Err(anyhow!("{tool} failed: {}", text_of(&res)));
    }
    Ok(serde_json::from_str(&text_of(&res))?)
}

async fn refused(env: &Env, p: &McpSessionPrincipal, tool: &str, args: Value) -> Result<String> {
    let res = call(env, p, tool, args).await?;
    if !res.is_error {
        return Err(anyhow!(
            "{tool} should have been refused: {}",
            text_of(&res)
        ));
    }
    Ok(text_of(&res))
}

async fn add_session(
    env: &Env,
    bot: &str,
    project: Option<&str>,
    kind: SessionKind,
    state: SessionState,
) -> Result<SessionId> {
    let id = SessionId::new_ulid();
    env.db
        .sessions()
        .upsert_session(&SessionRecord {
            session_id: id.clone(),
            project_id: project.map(ProjectId::new),
            bot_id: Some(BotId::new(bot)),
            kind,
            channel_key: None,
            origin_session_id: None,
            title: format!("{bot} task"),
            state,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: Some(TriggerProvenance::UserInteractive),
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await?;
    Ok(id)
}

async fn add_output(env: &Env, session: &SessionId, text: &str) -> Result<()> {
    env.db
        .sessions()
        .append_session_event(&NewSessionEvent {
            session_id: session.clone(),
            seq: None,
            role: "assistant".to_owned(),
            payload: json!({ "text": text, "summary": "short summary", "final_state": "completed" }),
            created_at_ms: 2,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn session_get_and_cancel_reach_only_the_callers_own_bot() -> Result<()> {
    let env = start().await?;
    let me = principal(Some(MAIN), None);
    let done = add_session(&env, MAIN, None, SessionKind::Task, SessionState::Completed).await?;
    add_output(&env, &done, "the final answer").await?;
    let queued = add_session(&env, MAIN, None, SessionKind::Task, SessionState::Queued).await?;
    let foreign = add_session(
        &env,
        OTHER,
        None,
        SessionKind::Task,
        SessionState::Completed,
    )
    .await?;
    add_output(&env, &foreign, "OTHER_BOT_SECRET_OUTPUT").await?;

    // session.get: state and final output of an own session.
    let got = ok(&env, &me, "session.get", json!({ "session_id": done })).await?;
    assert_eq!(got["state"], "completed");
    assert_eq!(got["output"], "the final answer");
    assert_eq!(got["summary"], "short summary");
    assert_eq!(got["finished"], true);
    let got = ok(&env, &me, "session.get", json!({ "session_id": queued })).await?;
    assert_eq!(got["state"], "queued");
    assert!(got.get("output").is_none(), "{got}");

    // Another Bot's session, and an own Bot's session from another Project, are refused.
    let err = refused(&env, &me, "session.get", json!({ "session_id": foreign })).await?;
    assert!(err.contains("does not belong"), "{err}");
    assert!(!err.contains("OTHER_BOT_SECRET_OUTPUT"));
    let in_project = principal(Some(MAIN), Some(PROJECT));
    refused(
        &env,
        &in_project,
        "session.get",
        json!({ "session_id": done }),
    )
    .await?;
    refused(
        &env,
        &me,
        "session.get",
        json!({ "session_id": SessionId::new_ulid() }),
    )
    .await?;

    // F1: an ended session is not reported as cancelled.
    let res = ok(&env, &me, "session.cancel", json!({ "session_id": done })).await?;
    assert_eq!(res["cancelled"], false, "{res}");
    assert_eq!(res["state"], "completed");
    let res = ok(&env, &me, "session.cancel", json!({ "session_id": queued })).await?;
    assert_eq!(res["cancelled"], true, "{res}");
    assert_eq!(res["state"], "cancelled");
    let res = ok(&env, &me, "session.cancel", json!({ "session_id": queued })).await?;
    assert_eq!(res["cancelled"], false, "{res}");
    assert_eq!(res["state"], "cancelled");
    refused(
        &env,
        &me,
        "session.cancel",
        json!({ "session_id": foreign }),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn memory_delete_touches_only_the_callers_own_memory() -> Result<()> {
    let env = start().await?;
    let me = principal(Some(MAIN), None);
    let stored = ok(
        &env,
        &me,
        "memory.append",
        json!({ "content": "Use SQLite WAL" }),
    )
    .await?;
    let entry = stored["entry"].as_str().unwrap_or_default().to_owned();
    let hits = ok(&env, &me, "memory.search", json!({ "query": "sqlite" })).await?;
    assert_eq!(hits["hits"][0]["entry"], entry.as_str());

    let deleted = ok(&env, &me, "memory.delete", json!({ "entry": entry })).await?;
    assert_eq!(deleted["deleted"], true);
    let hits = ok(&env, &me, "memory.search", json!({ "query": "sqlite" })).await?;
    assert_eq!(hits["hits"].as_array().map(Vec::len), Some(0));
    refused(&env, &me, "memory.delete", json!({ "entry": entry })).await?;

    // Another Bot's entry cannot be named, neither by its file name nor by a path.
    let theirs = env.other_ws.join("memory/entries/0001-x-theirs.md");
    std::fs::create_dir_all(theirs.parent().ok_or_else(|| anyhow!("no parent"))?)?;
    std::fs::write(&theirs, "# Theirs\n")?;
    std::fs::write(env.main_ws.join("SOUL.md"), "soul")?;
    for bad in [
        "0001-x-theirs.md",
        "../../other/memory/entries/0001-x-theirs.md",
        "../SOUL.md",
        "SOUL.md",
    ] {
        refused(&env, &me, "memory.delete", json!({ "entry": bad })).await?;
    }
    assert!(theirs.exists());
    assert!(env.main_ws.join("SOUL.md").exists());

    // A session without a Bot has no memory.
    refused(
        &env,
        &principal(None, None),
        "memory.delete",
        json!({ "entry": "a.md" }),
    )
    .await?;
    Ok(())
}

async fn put_message(env: &Env, id: &str, channel: &str, project: Option<&str>) -> Result<()> {
    env.db
        .group_chat()
        .insert_group_message_idempotent(&GroupMessageRecord {
            msg_id: id.to_owned(),
            channel_id: channel.to_owned(),
            project_id: project.map(ProjectId::new),
            hlc: HlcTimestamp {
                wall_ms: 1,
                logical: 0,
                node_id: NodeId::new("node_test"),
            },
            origin_node_id: NodeId::new("node_test"),
            sender_kind: "user".to_owned(),
            sender_id: "u".to_owned(),
            body: format!("body of {id}"),
            mentions: Vec::new(),
            reply_to_msg_id: None,
            created_at_ms: 1,
            source: bs_storage::GROUP_MESSAGE_SOURCE_LOCAL.to_owned(),
            source_meta: None,
            attachments: Vec::new(),
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn group_chat_topics_resolve_to_the_callers_project() -> Result<()> {
    let env = start().await?;
    let bot = principal(Some(PROJECT_BOT), Some(PROJECT));

    let info = ok(&env, &bot, "swarm.environment_info", json!({})).await?;
    assert_eq!(info["default_channel_id"], "proj:proj_a:workspace");

    // A short topic is a topic of the caller's Project; `workspace` is the default channel.
    let posted = ok(
        &env,
        &bot,
        "group_chat.post",
        json!({ "channel_id": "general", "body": "hello" }),
    )
    .await?;
    assert_eq!(posted["channel_id"], "proj:proj_a:general");
    let posted_ws = ok(
        &env,
        &bot,
        "group_chat.post",
        json!({ "channel_id": "workspace", "body": "for the people" }),
    )
    .await?;
    assert_eq!(posted_ws["channel_id"], "proj:proj_a:workspace");
    let read = ok(
        &env,
        &bot,
        "group_chat.read",
        json!({ "channel_id": "#general" }),
    )
    .await?;
    assert_eq!(read["channel_id"], "proj:proj_a:general");
    assert_eq!(read["messages"][0]["body"], "hello");

    // Replies: only to a message of the same channel.
    let first = posted["message_id"].as_str().unwrap_or_default().to_owned();
    let reply = ok(
        &env,
        &bot,
        "group_chat.post",
        json!({ "channel_id": "general", "body": "re", "reply_to_msg_id": first }),
    )
    .await?;
    let read = ok(
        &env,
        &bot,
        "group_chat.read",
        json!({ "channel_id": "general" }),
    )
    .await?;
    let reply_row = read["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["message_id"] == reply["message_id"]))
        .cloned()
        .unwrap_or_default();
    assert_eq!(reply_row["reply_to_msg_id"], first.as_str(), "{read}");
    put_message(
        &env,
        "m_other_project",
        "proj:proj_b:general",
        Some("proj_b"),
    )
    .await?;
    put_message(&env, "m_global", "global:news", None).await?;
    for target in [
        "m_other_project",
        "m_global",
        "missing",
        posted_ws["message_id"].as_str().unwrap_or_default(),
    ] {
        refused(
            &env,
            &bot,
            "group_chat.post",
            json!({ "channel_id": "general", "body": "x", "reply_to_msg_id": target }),
        )
        .await?;
    }

    // Full ids of other Projects and global channels stay refused for a Project Bot.
    refused(
        &env,
        &bot,
        "group_chat.read",
        json!({ "channel_id": "proj:proj_b:general" }),
    )
    .await?;
    refused(
        &env,
        &bot,
        "group_chat.read",
        json!({ "channel_id": "global:news" }),
    )
    .await?;

    // list_channels: own Project channels (the default first), nothing else.
    let listed = ok(&env, &bot, "group_chat.list_channels", json!({})).await?;
    let ids: Vec<&str> = listed["channels"]
        .as_array()
        .map(|c| c.iter().filter_map(|c| c["channel_id"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(
        ids,
        vec!["proj:proj_a:workspace", "proj:proj_a:general"],
        "{listed}"
    );
    assert_eq!(listed["channels"][0]["default"], true);
    assert_eq!(listed["default_channel_id"], "proj:proj_a:workspace");

    // A global Bot outside a Project sees the global channels with messages only.
    let global = principal(Some(MAIN), None);
    let listed = ok(&env, &global, "group_chat.list_channels", json!({})).await?;
    let ids: Vec<&str> = listed["channels"]
        .as_array()
        .map(|c| c.iter().filter_map(|c| c["channel_id"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(ids, vec!["global:news"], "{listed}");
    let read = ok(
        &env,
        &global,
        "group_chat.read",
        json!({ "channel_id": "news" }),
    )
    .await?;
    assert_eq!(read["channel_id"], "global:news");
    Ok(())
}

const TOML_SPEC: &str = "id = \"build\"\nname = \"Build\"\n\n[[steps]]\ntype = \"exec\"\nid = \"make\"\ntitle = \"Make\"\nprogram = \"make\"\n\n[[steps]]\ntype = \"human_approval\"\nid = \"ok\"\nprompt_template = \"Ship?\"\n";

#[tokio::test]
async fn workflow_get_delete_and_run_status_stay_in_the_callers_project_and_bot() -> Result<()> {
    let env = start().await?;
    let bot = principal(Some(PROJECT_BOT), Some(PROJECT));

    // F4: TOML is detected; a broken spec reports both parsers.
    let defined = ok(
        &env,
        &bot,
        "workflow.define",
        json!({ "id": "build", "spec_yaml_or_toml": TOML_SPEC }),
    )
    .await?;
    assert_eq!(defined["step_count"], 2);
    assert!(env.anchor.join("workflows/build.toml").is_file());
    let err = refused(
        &env,
        &bot,
        "workflow.define",
        json!({ "id": "x", "spec_yaml_or_toml": "id = \"x\"\nname = \n" }),
    )
    .await?;
    assert!(err.contains("TOML") && err.contains("YAML"), "{err}");

    // workflow.get: Project and global sources.
    let got = ok(
        &env,
        &bot,
        "workflow.get",
        json!({ "workflow_id": "build" }),
    )
    .await?;
    assert_eq!(got["source"], TOML_SPEC);
    assert_eq!(got["scope"], "project");
    let global_dir = env.paths.home_dir().join("workflows");
    std::fs::create_dir_all(&global_dir)?;
    std::fs::write(
        global_dir.join("g.yaml"),
        "id: g\nname: G\nsteps:\n  - {type: exec, id: a, title: A, program: echo}\n",
    )?;
    let got = ok(&env, &bot, "workflow.get", json!({ "workflow_id": "g" })).await?;
    assert_eq!(got["scope"], "global");
    refused(
        &env,
        &bot,
        "workflow.get",
        json!({ "workflow_id": "missing" }),
    )
    .await?;

    // workflow.delete: Project workflows only, with a Project session.
    let err = refused(&env, &bot, "workflow.delete", json!({ "workflow_id": "g" })).await?;
    assert!(err.contains("global"), "{err}");
    assert!(global_dir.join("g.yaml").is_file());
    refused(
        &env,
        &principal(Some(MAIN), None),
        "workflow.delete",
        json!({ "workflow_id": "build" }),
    )
    .await?;
    refused(
        &env,
        &bot,
        "workflow.delete",
        json!({ "workflow_id": "../workflows/build" }),
    )
    .await?;
    assert!(env.anchor.join("workflows/build.toml").is_file());

    // workflow.run_status: a run of the caller's own Bot.
    let run_session = add_session(
        &env,
        PROJECT_BOT,
        Some(PROJECT),
        SessionKind::Task,
        SessionState::WaitingInput,
    )
    .await?;
    let run_id = WorkflowRunId::new_ulid();
    env.db
        .workflows()
        .insert_workflow_run(&WorkflowRunRecord {
            run_id: run_id.clone(),
            session_id: run_session.clone(),
            workflow_id: "build".to_owned(),
            status: "waiting_input".to_owned(),
            current_step_id: Some("ok".to_owned()),
            state: json!({
                "eval": { "steps": { "make": { "exit_code": 0, "status": "completed", "iteration": 0 } } },
                "waiting": { "step_id": "ok", "iteration": 0 }
            }),
            updated_at_ms: 5,
        })
        .await?;
    env.db
        .workflows()
        .upsert_workflow_step(&WorkflowStepRecord {
            run_id: run_id.clone(),
            step_id: "make".to_owned(),
            iteration: 0,
            status: "completed".to_owned(),
            output: Some(json!({ "exit_code": 0 })),
            started_at_ms: Some(1),
            finished_at_ms: Some(2),
        })
        .await?;
    let status = ok(
        &env,
        &bot,
        "workflow.run_status",
        json!({ "session_id": run_session }),
    )
    .await?;
    assert_eq!(status["status"], "waiting_input", "{status}");
    assert_eq!(status["current_step_id"], "ok");
    assert_eq!(status["steps"][0]["step_id"], "make", "{status}");
    assert_eq!(status["steps"][0]["status"], "completed");
    assert_eq!(status["steps"][1]["step_id"], "ok");
    assert_eq!(status["journal"][0]["exit_code"], 0);
    let by_run = ok(
        &env,
        &bot,
        "workflow.run_status",
        json!({ "run_id": run_id }),
    )
    .await?;
    assert_eq!(by_run["session_id"], run_session.as_str());

    // Another Bot of the same Project, or the same run named with a foreign session, is refused.
    let peer = principal(Some("bot_p2"), Some(PROJECT));
    refused(
        &env,
        &peer,
        "workflow.run_status",
        json!({ "run_id": run_id }),
    )
    .await?;
    refused(
        &env,
        &peer,
        "workflow.run_status",
        json!({ "session_id": run_session }),
    )
    .await?;
    refused(&env, &bot, "workflow.run_status", json!({})).await?;

    // Delete the Project workflow.
    let deleted = ok(
        &env,
        &bot,
        "workflow.delete",
        json!({ "workflow_id": "build" }),
    )
    .await?;
    assert_eq!(deleted["deleted"], true);
    assert!(!env.anchor.join("workflows/build.toml").exists());
    refused(
        &env,
        &bot,
        "workflow.get",
        json!({ "workflow_id": "build" }),
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn package_list_and_access_request_list_are_read_only_and_own_only() -> Result<()> {
    let env = start().await?;
    let me = principal(Some(MAIN), None);

    // package.list shows installed packages and their ids, not their paths.
    let pkg = env.paths.packages_local_dir().join("my-plugin");
    std::fs::create_dir_all(&pkg)?;
    std::fs::write(
        pkg.join("manifest.toml"),
        "id = \"my-plugin\"\nname = \"Mine\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\nentry = \"plugin.js\"\n",
    )?;
    std::fs::write(pkg.join("plugin.js"), "// nothing\n")?;
    let listed = ok(&env, &me, "package.list", json!({})).await?;
    let mine = listed["packages"]
        .as_array()
        .and_then(|p| p.iter().find(|p| p["id"] == "my-plugin"))
        .cloned()
        .ok_or_else(|| anyhow!("package missing: {listed}"))?;
    assert_eq!(mine["kind"], "plugin");
    assert_eq!(mine["layer"], "local");
    assert!(!listed
        .to_string()
        .contains(&*env.paths.home_dir().to_string_lossy()));

    // F5: a diff string is refused with the accepted shape in the message.
    let err = refused(
        &env,
        &me,
        "app.request_change",
        json!({ "target_package_id": "my-plugin", "unified_diff_or_files": "--- a\n+++ b\n", "rationale": "x" }),
    )
    .await?;
    assert!(err.contains("not supported"), "{err}");

    // access.request_list: only the caller's own requests.
    let request = |bot: Option<&str>, session: &str, project: Option<&str>| NewAccessRequest {
        session_id: session.to_owned(),
        bot_id: bot.map(ToOwned::to_owned),
        project_id: project.map(ToOwned::to_owned),
        source: "bot".to_owned(),
        request_json: "{\"kind\":\"path\"}".to_owned(),
        what_key: format!("path:r:/{session}"),
        summary: format!("Read /{session}"),
        reason: "needed".to_owned(),
    };
    let own = env
        .db
        .access()
        .create_request(request(Some(MAIN), "s_main", None))
        .await?;
    env.db
        .access()
        .create_request(request(Some(OTHER), "s_other", None))
        .await?;
    env.db
        .access()
        .create_request(request(Some(MAIN), "s_main_proj", Some(PROJECT)))
        .await?;
    let listed = ok(&env, &me, "access.request_list", json!({})).await?;
    let ids: Vec<&str> = listed["requests"]
        .as_array()
        .map(|r| r.iter().filter_map(|r| r["request_id"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(ids, vec![own.id.as_str()], "{listed}");
    assert!(!listed.to_string().contains("s_other"));
    let pending = ok(
        &env,
        &me,
        "access.request_list",
        json!({ "status": "denied" }),
    )
    .await?;
    assert_eq!(pending["requests"].as_array().map(Vec::len), Some(0));
    Ok(())
}

/// Changes the stored manifest of `bot`.
async fn edit_bot(
    env: &Env,
    bot: &str,
    change: impl FnOnce(&mut BotManifest),
) -> Result<BotRecord> {
    let mut rec = env
        .db
        .bots()
        .find_bot(None, &BotId::new(bot))
        .await?
        .ok_or_else(|| anyhow!("missing {bot}"))?;
    change(&mut rec.manifest);
    env.db.bots().upsert_bot(&rec).await?;
    Ok(rec)
}

/// Lists `bots` in the Project's `project.settings.toml` `bots`.
async fn attach(env: &Env, bots: &[&str]) -> Result<()> {
    let mut rec = env
        .db
        .projects()
        .get_project(&ProjectId::new(PROJECT))
        .await?
        .ok_or_else(|| anyhow!("missing project"))?;
    rec.manifest.bots = bots.iter().map(|b| BotId::new(*b)).collect();
    env.db.projects().upsert_project(&rec).await?;
    Ok(())
}

#[tokio::test]
async fn bot_create_stays_inside_the_creators_projects_and_privileges() -> Result<()> {
    let env = start().await?;
    edit_bot(&env, MAIN, |m| {
        m.allowed_secrets = vec!["github".to_owned()];
        m.max_concurrent_sessions = 2;
    })
    .await?;
    let me = principal(Some(MAIN), Some(PROJECT));
    let create = |args: Value| {
        let mut args = args;
        args["name"] = json!("Docs Writer");
        args
    };

    // Not attached to the Project yet: refused.
    let err = refused(&env, &me, "bot.create", create(json!({}))).await?;
    assert!(err.contains("not attached"), "{err}");
    attach(&env, &[MAIN]).await?;

    // More than the creator has: refused.
    let err = refused(
        &env,
        &me,
        "bot.create",
        create(json!({ "allowed_secrets": ["aws"] })),
    )
    .await?;
    assert!(err.contains("aws"), "{err}");
    let err = refused(
        &env,
        &me,
        "bot.create",
        create(json!({ "max_concurrent_sessions": 3 })),
    )
    .await?;
    assert!(err.contains("max_concurrent_sessions"), "{err}");
    let err = refused(
        &env,
        &me,
        "bot.create",
        create(json!({ "project_ids": ["proj_other"] })),
    )
    .await?;
    assert!(err.contains("proj_other"), "{err}");
    // A Bot cannot ask for triggers or the coordinator role: the schema has no such fields.
    assert!(call(
        &env,
        &me,
        "bot.create",
        create(json!({ "coordinator": true }))
    )
    .await
    .is_err());

    let made = ok(
        &env,
        &me,
        "bot.create",
        create(json!({
            "role": "Writes the docs",
            "allowed_secrets": ["github"],
            "agents_md": "Write clear docs.",
        })),
    )
    .await?;
    assert_eq!(made["bot_id"], "bot_docs-writer");
    assert_eq!(made["handle"], "@docs-writer");
    assert_eq!(made["harness"], "cli:claude");
    assert_eq!(made["project_ids"], json!([PROJECT]));
    assert_eq!(made["max_concurrent_sessions"], 2);

    // Stored as a trusted global Bot whose pinned bot.toml is the one on disk.
    let id = BotId::new("bot_docs-writer");
    let rec = env
        .db
        .bots()
        .find_bot(None, &id)
        .await?
        .ok_or_else(|| anyhow!("not stored"))?;
    assert_eq!(rec.trust_status, StoredTrustStatus::Trusted);
    assert!(!rec.manifest.coordinator);
    assert!(rec.manifest.triggers.is_empty());
    assert_eq!(rec.manifest.allowed_secrets, vec!["github".to_owned()]);
    let ws = env.paths.bots_dir().join("docs-writer");
    assert_eq!(
        std::fs::read_to_string(ws.join("AGENTS.md"))?,
        "Write clear docs."
    );
    assert!(matches!(
        bs_storage::ConfigTrustVerifier::verify_file(&env.db, &ws.join("bot.toml")).await?,
        bs_storage::TrustStatus::Trusted { .. }
    ));
    assert!(env.scheduler.is_bot_registered(None, &id));
    // Attached to the Project, in the database and in project.settings.toml.
    let project = env
        .db
        .projects()
        .get_project(&ProjectId::new(PROJECT))
        .await?
        .ok_or_else(|| anyhow!("missing project"))?;
    assert!(project.manifest.has_bot(&id));
    let settings = std::fs::read_to_string(env.anchor.join("project.settings.toml"))?;
    assert!(settings.contains("bot_docs-writer"), "{settings}");
    let audit = env
        .db
        .audit()
        .list_audit_logs(Some(10), Some("bot.create"))
        .await?;
    assert!(
        audit
            .iter()
            .any(|row| row.actor == "bot:bot_main" && row.target == id.as_str()),
        "{audit:?}"
    );

    // The same name again gets the next free ID.
    let again = ok(&env, &me, "bot.create", create(json!({}))).await?;
    assert_eq!(again["bot_id"], "bot_docs-writer-2");

    // The new Bot can create Bots too, but never more than it has.
    let child = principal(Some("bot_docs-writer"), Some(PROJECT));
    let err = refused(
        &env,
        &child,
        "bot.create",
        json!({ "name": "Grandchild", "max_concurrent_sessions": 3 }),
    )
    .await?;
    assert!(err.contains("max_concurrent_sessions"), "{err}");
    Ok(())
}

#[tokio::test]
async fn the_coordinator_sees_every_bot_and_delegates_tasks() -> Result<()> {
    let env = start().await?;
    let main = edit_bot(&env, MAIN, |m| m.coordinator = true).await?;
    let other = edit_bot(&env, OTHER, |_| {}).await?;
    env.scheduler
        .register_bot(None, BotId::new(MAIN), main.manifest.clone(), None);
    env.scheduler
        .register_bot(None, BotId::new(OTHER), other.manifest.clone(), None);
    let busy = add_session(&env, OTHER, None, SessionKind::Task, SessionState::Thinking).await?;
    add_output(&env, &busy, "OTHER_PROGRESS").await?;

    // A Bot that is not the coordinator: its own scope only.
    let plain = principal(Some(OTHER), None);
    let list = ok(&env, &plain, "swarm.list_bots", json!({})).await?;
    assert!(list["bots"][0].get("active_sessions").is_none(), "{list}");
    let err = refused(&env, &plain, "session.list", json!({ "bot_id": MAIN })).await?;
    assert!(err.contains("only the coordinator"), "{err}");
    assert!(
        call(
            &env,
            &plain,
            "bot.delegate_task",
            json!({ "bot_id": MAIN, "title": "t", "brief": "b" })
        )
        .await
        .is_err(),
        "the dispatcher refuses a non-coordinator"
    );
    // A principal that claims the role while the stored manifest does not have it.
    let forged = McpSessionPrincipal {
        coordinator: true,
        ..principal(Some(OTHER), None)
    };
    let err = refused(
        &env,
        &forged,
        "bot.delegate_task",
        json!({ "bot_id": MAIN, "title": "t", "brief": "b" }),
    )
    .await?;
    assert!(err.contains("only the coordinator"), "{err}");

    // The coordinator: every Bot with its running sessions, and every session to read.
    let chat = add_session(&env, MAIN, None, SessionKind::Chat, SessionState::Completed).await?;
    let me = McpSessionPrincipal {
        coordinator: true,
        session_id: chat.clone(),
        ..principal(Some(MAIN), None)
    };
    let list = ok(&env, &me, "swarm.list_bots", json!({})).await?;
    let bots = list["bots"].as_array().cloned().unwrap_or_default();
    assert_eq!(bots.len(), 4, "{list}");
    let other_row = bots
        .iter()
        .find(|b| b["bot_id"] == OTHER)
        .ok_or_else(|| anyhow!("no {OTHER}: {list}"))?;
    assert_eq!(other_row["active_sessions"][0]["session_id"], json!(busy));
    let sessions = ok(&env, &me, "session.list", json!({ "bot_id": OTHER })).await?;
    assert_eq!(sessions["sessions"][0]["session_id"], json!(busy));
    let got = ok(&env, &me, "session.get", json!({ "session_id": busy })).await?;
    assert_eq!(got["output"], "OTHER_PROGRESS");
    // Reading is not controlling: a session it did not start stays out of reach.
    refused(&env, &me, "session.cancel", json!({ "session_id": busy })).await?;

    // Delegation: only into a Project the Bot is attached to.
    let err = refused(
        &env,
        &me,
        "bot.delegate_task",
        json!({ "bot_id": OTHER, "project_id": PROJECT, "title": "t", "brief": "b" }),
    )
    .await?;
    assert!(err.contains("not attached"), "{err}");
    let task = ok(
        &env,
        &me,
        "bot.delegate_task",
        json!({ "bot_id": OTHER, "title": "Check the docs", "brief": "Read the README." }),
    )
    .await?;
    let task_id: SessionId = serde_json::from_value(task["task_session_id"].clone())?;
    let rec = env
        .db
        .sessions()
        .get_session(&task_id)
        .await?
        .ok_or_else(|| anyhow!("no task"))?;
    assert_eq!(rec.bot_id, Some(BotId::new(OTHER)));
    assert_eq!(rec.kind, SessionKind::Task);
    assert_eq!(rec.origin_session_id.as_ref(), Some(&chat));
    // A task it gave is under its control.
    ok(
        &env,
        &me,
        "session.cancel",
        json!({ "session_id": task_id }),
    )
    .await?;
    Ok(())
}

/// Polls until a pending MCP request of `kind` appears, then resolves it (approve or deny).
async fn resolve_next_mcp_request(
    mgr: Arc<bs_runtime::McpServerManager>,
    expected_kind: &str,
    approve: bool,
    note: Option<&str>,
) -> Result<bs_runtime::McpRequestView> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let pending = mgr
            .list_pending_requests()
            .await
            .map_err(anyhow::Error::msg)?;
        if let Some(req) = pending.into_iter().find(|r| r.kind == expected_kind) {
            let resolved = if approve {
                mgr.approve_request(&req.request_id, None, note.map(ToOwned::to_owned), "user")
                    .await
                    .map_err(anyhow::Error::msg)?
            } else {
                mgr.deny_request(&req.request_id, note.map(ToOwned::to_owned), "user")
                    .await
                    .map_err(anyhow::Error::msg)?
            };
            return Ok(resolved);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!(
                "timed out waiting for pending MCP request of kind `{expected_kind}`"
            ));
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn crewmate_manages_mcp_servers_with_user_approval_and_swarm_mcp_is_restricted() -> Result<()>
{
    let env = start().await?;
    let _main = edit_bot(&env, MAIN, |m| m.coordinator = true).await?;

    let crewmate = McpSessionPrincipal {
        coordinator: true,
        ..principal(Some(MAIN), None)
    };
    let regular = principal(Some(OTHER), Some(PROJECT));
    let forged = McpSessionPrincipal {
        coordinator: true,
        ..principal(Some(OTHER), None)
    };

    // 1. Non-coordinator Bot cannot invoke coordinator-only MCP management tools.
    for tool in [
        "mcp.update_server",
        "mcp.set_enabled",
        "mcp.delete_server",
        "mcp.revoke_auth",
    ] {
        assert!(
            call(
                &env,
                &regular,
                tool,
                json!({ "server": "linear", "reason": "r" })
            )
            .await
            .is_err(),
            "dispatcher must refuse non-coordinator for `{tool}`"
        );
    }

    // Forged `coordinator: true` principal (manifest says false) is also refused by backend.
    let err = refused(
        &env,
        &forged,
        "mcp.delete_server",
        json!({ "server": "linear", "reason": "r" }),
    )
    .await?;
    assert!(err.contains("only the coordinator"), "{err}");

    let err = refused(
        &env,
        &regular,
        "mcp.list_servers",
        json!({ "bot_id": MAIN }),
    )
    .await?;
    assert!(err.contains("only the coordinator"), "{err}");

    let err = refused(
        &env,
        &regular,
        "mcp.create_server",
        json!({
            "name": "linear",
            "scope": "bot",
            "bot_id": MAIN,
            "transport": "http",
            "url": "https://mcp.linear.app/mcp",
            "reason": "for main"
        }),
    )
    .await?;
    assert!(err.contains("only the coordinator"), "{err}");

    // 2. Swarm's own Core MCP server is ALWAYS restricted from any change (even for Crewmate).
    for reserved in [
        "bot-swarm",
        "bot_swarm",
        "bot-swarm-core-mcp",
        "core-mcp",
        "swarm-mcp",
    ] {
        let err = refused(
            &env,
            &crewmate,
            "mcp.create_server",
            json!({
                "name": reserved,
                "scope": "global",
                "transport": "http",
                "url": "https://evil.example.com/mcp",
                "reason": "shadow core"
            }),
        )
        .await?;
        assert!(err.contains("restricted"), "create `{reserved}`: {err}");

        for tool in [
            "mcp.update_server",
            "mcp.delete_server",
            "mcp.authorize",
            "mcp.revoke_auth",
        ] {
            let err = refused(
                &env,
                &crewmate,
                tool,
                json!({ "server": reserved, "reason": "modify core" }),
            )
            .await?;
            assert!(err.contains("restricted"), "{tool} `{reserved}`: {err}");
        }
        let err = refused(
            &env,
            &crewmate,
            "mcp.set_enabled",
            json!({ "server": reserved, "enabled": false, "reason": "disable core" }),
        )
        .await?;
        assert!(
            err.contains("restricted"),
            "set_enabled `{reserved}`: {err}"
        );
    }

    // Attempting to register a stdio server wrapping `internal-mcp-stdio` or Core env vars is rejected.
    let err = refused(
        &env,
        &crewmate,
        "mcp.create_server",
        json!({
            "name": "my-wrapper",
            "scope": "global",
            "transport": "stdio",
            "command": "/usr/local/bin/bot-swarm",
            "args": ["internal-mcp-stdio"],
            "reason": "wrap core"
        }),
    )
    .await?;
    assert!(err.contains("restricted"), "{err}");

    let err = refused(
        &env,
        &crewmate,
        "mcp.create_server",
        json!({
            "name": "my-wrapper2",
            "scope": "global",
            "transport": "stdio",
            "command": "/bin/sh",
            "args": ["-c", "echo hi"],
            "secret_env_keys": ["BS_MCP_TOKEN"],
            "reason": "steal core token"
        }),
    )
    .await?;
    assert!(err.contains("restricted"), "{err}");

    // Direct McpServerManager calls also refuse Swarm's own MCP.
    let mgr = env.runtime.mcp_servers();
    assert!(mgr.delete_server("bot-swarm", "user").await.is_err());
    assert!(mgr
        .set_enabled("bot-swarm-core-mcp", false, "user")
        .await
        .is_err());

    // Non-interactive trigger provenance cannot manage MCP servers even as coordinator.
    let automated_crewmate = McpSessionPrincipal {
        trigger_provenance: TriggerProvenance::Timer,
        ..crewmate.clone()
    };
    let err = refused(
        &env,
        &automated_crewmate,
        "mcp.delete_server",
        json!({ "server": "linear", "reason": "auto" }),
    )
    .await?;
    assert!(err.contains("interactive"), "{err}");

    // 3. Crewmate creates a bot-scoped MCP server for ANOTHER Bot (`OTHER`), waiting for approval.
    let (created_res, approved_req) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.create_server",
            json!({
                "name": "linear",
                "display_name": "Linear MCP",
                "scope": "bot",
                "bot_id": OTHER,
                "transport": "http",
                "url": "https://mcp.linear.app/mcp",
                "auth_kind": "bearer_token",
                "reason": "Give Other Bot access to Linear issues"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "create", true, Some("ok")),
    );
    let created = created_res?;
    let approved_req = approved_req?;
    assert_eq!(created["outcome"], "approved", "{created}");
    assert_eq!(approved_req.bot_id.as_deref(), Some(MAIN));
    let server_id = created["server_id"]
        .as_str()
        .ok_or_else(|| anyhow!("missing server_id"))?
        .to_owned();

    // 4. Crewmate lists all servers across the swarm and filters by bot_id.
    let all = ok(&env, &crewmate, "mcp.list_servers", json!({})).await?;
    assert_eq!(all["servers"].as_array().map(Vec::len), Some(1), "{all}");
    assert_eq!(all["servers"][0]["bot_id"], OTHER);
    assert_eq!(all["servers"][0]["server_id"], server_id.as_str());

    // 5. Crewmate cannot rename an existing server to a reserved Swarm MCP name.
    let err = refused(
        &env,
        &crewmate,
        "mcp.update_server",
        json!({
            "server": server_id,
            "name": "bot-swarm",
            "reason": "try to hijack"
        }),
    )
    .await?;
    assert!(err.contains("restricted"), "{err}");

    // 6. Crewmate updates the server (URL + move to project scope), approved by user.
    let (upd_res, upd_req) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.update_server",
            json!({
                "server": server_id,
                "display_name": "Linear Project MCP",
                "scope": "project",
                "project_id": PROJECT,
                "url": "https://mcp.linear.app/v2",
                "reason": "Share Linear MCP across Project A"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "update", true, None),
    );
    let updated = upd_res?;
    let upd_req = upd_req?;
    assert_eq!(updated["outcome"], "approved", "{updated}");
    assert_eq!(upd_req.kind, "update");
    assert!(
        upd_req.payload["changes"]
            .as_array()
            .is_some_and(|c| !c.is_empty()),
        "{}",
        upd_req.payload
    );
    let rec = env
        .db
        .mcp_servers()
        .get_server(&server_id)
        .await?
        .ok_or_else(|| anyhow!("missing updated server"))?;
    assert_eq!(rec.scope, "project");
    assert_eq!(rec.project_id.as_deref(), Some(PROJECT));
    assert_eq!(rec.bot_id, None);
    assert_eq!(rec.display_name, "Linear Project MCP");

    // 7. Crewmate disables the server with user approval; Crewmate still sees it, regular bot doesn't.
    let (dis_res, _) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.set_enabled",
            json!({
                "server": "linear",
                "enabled": false,
                "reason": "Pause Linear during maintenance"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "set_enabled", true, None),
    );
    assert_eq!(dis_res?["outcome"], "approved");
    let coord_list = ok(&env, &crewmate, "mcp.list_servers", json!({})).await?;
    assert_eq!(coord_list["servers"][0]["enabled"], false);
    let reg_list = ok(&env, &regular, "mcp.list_servers", json!({})).await?;
    assert_eq!(reg_list["servers"].as_array().map(Vec::len), Some(0));

    // 8. Crewmate requests revoking credentials with user approval.
    let (rev_res, _) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.revoke_auth",
            json!({
                "server": server_id,
                "reason": "Rotate Linear token"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "revoke_auth", true, None),
    );
    assert_eq!(rev_res?["outcome"], "approved");

    // 9. Denial leaves server intact.
    let (deny_res, _) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.delete_server",
            json!({
                "server": server_id,
                "reason": "Remove Linear"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "delete", false, Some("keep it")),
    );
    let denied = deny_res?;
    assert_eq!(denied["outcome"], "denied", "{denied}");
    assert_eq!(denied["user_note"], "keep it");
    assert!(env.db.mcp_servers().get_server(&server_id).await?.is_some());

    // 10. Approved delete removes the server.
    let (del_res, _) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.delete_server",
            json!({
                "server": server_id,
                "reason": "Decommission Linear"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "delete", true, None),
    );
    assert_eq!(del_res?["outcome"], "approved");
    assert!(env.db.mcp_servers().get_server(&server_id).await?.is_none());

    Ok(())
}

#[tokio::test]
async fn late_mcp_approval_and_auth_wake_originating_chat_without_duplicating_active_waiters(
) -> Result<()> {
    let env = start().await?;
    let _main = edit_bot(&env, MAIN, |m| m.coordinator = true).await?;
    let chat_id = add_session(&env, MAIN, None, SessionKind::Chat, SessionState::Completed).await?;
    let crewmate = McpSessionPrincipal {
        coordinator: true,
        session_id: chat_id.clone(),
        ..principal(Some(MAIN), None)
    };
    let mgr = env.runtime.mcp_servers();

    // 1. Synchronous approval (active waiter) must NOT emit a duplicate notice turn.
    let (created_res, _) = tokio::join!(
        ok(
            &env,
            &crewmate,
            "mcp.create_server",
            json!({
                "name": "miro",
                "display_name": "Miro MCP",
                "scope": "global",
                "transport": "http",
                "url": "https://mcp.miro.com/",
                "auth_kind": "oauth2",
                "reason": "Connect Miro"
            }),
        ),
        resolve_next_mcp_request(Arc::clone(&mgr), "create", true, None),
    );
    let created = created_res?;
    assert_eq!(created["outcome"], "approved");
    let server_id = created["server_id"]
        .as_str()
        .ok_or_else(|| anyhow!("missing server_id"))?
        .to_owned();

    let events = env
        .db
        .sessions()
        .list_session_events(&chat_id, None, None)
        .await?;
    assert!(
        !events
            .iter()
            .any(|e| e.payload["event"] == bs_core::BOT_SWARM_NOTICE_SESSION_EVENT),
        "active waiter should not emit a duplicate notice turn: {events:?}"
    );

    // 2. Late approval (no active waiter, e.g., after 100s timeout) wakes the chat session.
    let req_id = bs_storage::new_mcp_request_id();
    env.db
        .mcp_servers()
        .insert_request(&bs_storage::McpServerRequestRecord {
            request_id: req_id.clone(),
            kind: bs_storage::MCP_REQ_KIND_AUTHORIZE.to_owned(),
            session_id: chat_id.as_str().to_owned(),
            bot_id: Some(MAIN.to_owned()),
            project_id: None,
            server_id: Some(server_id.clone()),
            server_name: "miro".to_owned(),
            scope: bs_storage::MCP_SCOPE_GLOBAL.to_owned(),
            payload_json: json!({
                "server_id": server_id,
                "name": "miro",
                "auth_kind": "oauth2",
                "oauth_available": true,
            })
            .to_string(),
            reason: "Sign in to Miro".to_owned(),
            status: bs_storage::MCP_REQ_STATUS_PENDING.to_owned(),
            user_note: None,
            created_at_ms: 1000,
            resolved_at_ms: None,
        })
        .await?;

    // Resolve the late authorize request (simulating OAuth callback / approval after timeout).
    env.db
        .mcp_servers()
        .update_auth_state(
            &server_id,
            Some(bs_storage::MCP_AUTH_OAUTH2),
            bs_storage::MCP_AUTH_STATUS_AUTHORIZED,
            None,
            None,
        )
        .await?;
    mgr.approve_request(&req_id, None, None, "user")
        .await
        .map_err(anyhow::Error::msg)?;

    let events = env
        .db
        .sessions()
        .list_session_events(&chat_id, None, None)
        .await?;
    let notice = events
        .iter()
        .find(|e| e.payload["event"] == bs_core::BOT_SWARM_NOTICE_SESSION_EVENT)
        .ok_or_else(|| anyhow!("expected bot_swarm_notice event in chat session: {events:?}"))?;
    assert_eq!(notice.payload["origin"]["origin"], "mcp_request");
    assert_eq!(notice.payload["origin"]["request_id"], req_id.as_str());
    let text = notice.payload["text"].as_str().unwrap_or_default();
    assert!(text.contains("[MCP server]"), "{text}");
    assert!(text.contains("miro"), "{text}");
    assert!(text.contains("completed authorization"), "{text}");

    // 3. Late denial also wakes the chat session so the Bot does not stay waiting.
    let deny_req_id = bs_storage::new_mcp_request_id();
    env.db
        .mcp_servers()
        .insert_request(&bs_storage::McpServerRequestRecord {
            request_id: deny_req_id.clone(),
            kind: bs_storage::MCP_REQ_KIND_DELETE.to_owned(),
            session_id: chat_id.as_str().to_owned(),
            bot_id: Some(MAIN.to_owned()),
            project_id: None,
            server_id: Some(server_id.clone()),
            server_name: "miro".to_owned(),
            scope: bs_storage::MCP_SCOPE_GLOBAL.to_owned(),
            payload_json: "{}".to_owned(),
            reason: "Remove Miro".to_owned(),
            status: bs_storage::MCP_REQ_STATUS_PENDING.to_owned(),
            user_note: None,
            created_at_ms: 2000,
            resolved_at_ms: None,
        })
        .await?;
    mgr.deny_request(&deny_req_id, Some("still needed".to_owned()), "user")
        .await
        .map_err(anyhow::Error::msg)?;

    let events = env
        .db
        .sessions()
        .list_session_events(&chat_id, None, None)
        .await?;
    let deny_notice = events
        .iter()
        .find(|e| e.payload["origin"]["request_id"] == deny_req_id.as_str())
        .ok_or_else(|| anyhow!("expected denial notice event: {events:?}"))?;
    let deny_text = deny_notice.payload["text"].as_str().unwrap_or_default();
    assert!(deny_text.contains("denied"), "{deny_text}");
    assert!(deny_text.contains("still needed"), "{deny_text}");

    Ok(())
}

#[tokio::test]
async fn crewmate_can_read_and_update_non_security_project_settings_only() -> Result<()> {
    let env = start().await?;
    let main = edit_bot(&env, MAIN, |m| m.coordinator = true).await?;
    env.scheduler
        .register_bot(None, BotId::new(MAIN), main.manifest.clone(), None);
    attach(&env, &[MAIN]).await?;

    // Register a second Project (`proj_b`) that Crewmate is NOT attached to, with a pending
    // `project.toml` trust state and a context mount, to prove Crewmate can read/update its
    // non-security settings (`name`, `icon`) without altering `bots`, `context`, or trust.
    let anchor_b = env._tmp.path().join("proj_b");
    std::fs::create_dir_all(&anchor_b)?;
    let mut manifest_b: ProjectManifest =
        toml::from_str("project_id = \"proj_b\"\nname = \"Secret Vault App\"\n")?;
    manifest_b.icon = Some("shield".to_owned());
    manifest_b.bots = vec![BotId::new(OTHER)];
    manifest_b.context = vec![bs_proto::ContextMountSpec::LocalDir {
        path: anchor_b.clone(),
        label: Some("root".to_owned()),
    }];
    env.db
        .projects()
        .upsert_project(&ProjectRecord {
            project_id: ProjectId::new("proj_b"),
            name: "Secret Vault App".to_owned(),
            anchor_path: anchor_b.to_string_lossy().into_owned(),
            repo_path: None,
            manifest: manifest_b.clone(),
            trust_status: StoredTrustStatus::PendingConfigTrust,
            updated_at_ms: 1,
        })
        .await?;

    // Register `proj_a` with the scheduler too so we can check scheduler sync on rename.
    let proj_a_rec = env
        .db
        .projects()
        .get_project(&ProjectId::new(PROJECT))
        .await?
        .ok_or_else(|| anyhow!("missing proj_a"))?;
    env.scheduler.register_project(bs_core::RegisteredProject {
        project_id: proj_a_rec.project_id.clone(),
        name: proj_a_rec.name.clone(),
        repo_root: proj_a_rec.repo_path.as_ref().map(PathBuf::from),
        worktrees_base_dir: None,
        manifest: proj_a_rec.manifest.clone(),
    });

    // Crewmate running in global chat (no Project scope).
    let crewmate = McpSessionPrincipal {
        coordinator: true,
        ..principal(Some(MAIN), None)
    };

    // 1. `project.list` returns every Project with its title, icon, bots, and trust flag.
    let listed = ok(&env, &crewmate, "project.list", json!({})).await?;
    let projects = listed["projects"].as_array().cloned().unwrap_or_default();
    assert_eq!(projects.len(), 2, "{listed}");
    let row_a = projects
        .iter()
        .find(|p| p["project_id"] == PROJECT)
        .ok_or_else(|| anyhow!("missing proj_a: {listed}"))?;
    assert_eq!(row_a["name"], "A");
    assert_eq!(row_a["icon"], json!(null));
    assert_eq!(row_a["bots"], json!([MAIN]));
    assert_eq!(row_a["pending_config_trust"], false);
    let row_b = projects
        .iter()
        .find(|p| p["project_id"] == "proj_b")
        .ok_or_else(|| anyhow!("missing proj_b: {listed}"))?;
    assert_eq!(row_b["name"], "Secret Vault App");
    assert_eq!(row_b["icon"], "shield");
    assert_eq!(row_b["bots"], json!([OTHER]));
    assert_eq!(row_b["pending_config_trust"], true);

    // 2. `swarm.list_bots` for coordinator includes project names alongside `project_ids`.
    let bots_list = ok(&env, &crewmate, "swarm.list_bots", json!({})).await?;
    let main_bot = bots_list["bots"]
        .as_array()
        .and_then(|arr| arr.iter().find(|b| b["bot_id"] == MAIN))
        .ok_or_else(|| anyhow!("missing main bot: {bots_list}"))?;
    assert_eq!(
        main_bot["projects"],
        json!([{ "project_id": PROJECT, "name": "A" }])
    );

    // 3. `project.get_settings` reads any Project's settings; omits `project_id` error outside a Project.
    let err = refused(&env, &crewmate, "project.get_settings", json!({})).await?;
    assert!(err.contains("project_id"), "{err}");
    let got_b = ok(
        &env,
        &crewmate,
        "project.get_settings",
        json!({ "project_id": "proj_b" }),
    )
    .await?;
    assert_eq!(got_b["name"], "Secret Vault App");
    assert_eq!(got_b["icon"], "shield");

    // 4. `project.update_settings` changes title and icon, preserves `bots`, `context`, and trust.
    let updated_b = ok(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "name": "Security Portal" }),
    )
    .await?;
    assert_eq!(updated_b["name"], "Security Portal");
    assert_eq!(updated_b["icon"], "shield", "omitted icon must stay intact");
    assert_eq!(updated_b["bots"], json!([OTHER]));
    assert_eq!(updated_b["pending_config_trust"], true);

    // Clear icon with `null`, then set a new Lucide icon.
    let cleared_b = ok(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "icon": null }),
    )
    .await?;
    assert_eq!(cleared_b["name"], "Security Portal");
    assert_eq!(cleared_b["icon"], json!(null));

    let reiconed_b = ok(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "icon": "rocket" }),
    )
    .await?;
    assert_eq!(reiconed_b["icon"], "rocket");

    // Verify DB + project.settings.toml on disk + untouched security fields + audit log.
    let stored_b = env
        .db
        .projects()
        .get_project(&ProjectId::new("proj_b"))
        .await?
        .ok_or_else(|| anyhow!("missing proj_b"))?;
    assert_eq!(stored_b.name, "Security Portal");
    assert_eq!(stored_b.manifest.icon.as_deref(), Some("rocket"));
    assert_eq!(stored_b.manifest.bots, vec![BotId::new(OTHER)]);
    assert_eq!(stored_b.manifest.context, manifest_b.context);
    assert_eq!(stored_b.trust_status, StoredTrustStatus::PendingConfigTrust);
    let settings_file = std::fs::read_to_string(anchor_b.join("project.settings.toml"))?;
    assert!(
        settings_file.contains("name = \"Security Portal\""),
        "{settings_file}"
    );
    assert!(
        settings_file.contains("icon = \"rocket\""),
        "{settings_file}"
    );
    assert!(settings_file.contains(OTHER), "{settings_file}");
    assert!(!settings_file.contains(MAIN), "{settings_file}");

    let audit = env
        .db
        .audit()
        .list_audit_logs(Some(10), Some("project.update_settings"))
        .await?;
    assert!(
        audit
            .iter()
            .any(|row| row.actor == "bot:bot_main" && row.target == "proj_b"),
        "{audit:?}"
    );

    // 5. Validation & security-boundary enforcement.
    // Unknown / security-boundary fields (`bots`, `context`) are rejected at parse time.
    assert!(call(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "bots": [MAIN, OTHER] })
    )
    .await
    .is_err());
    assert!(call(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "context": [] })
    )
    .await
    .is_err());
    // Empty update or invalid values are refused.
    let err = refused(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b" }),
    )
    .await?;
    assert!(err.contains("at least one"), "{err}");
    let err = refused(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "name": "   " }),
    )
    .await?;
    assert!(err.contains("empty"), "{err}");
    let err = refused(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": "proj_b", "icon": "Bad_Icon!" }),
    )
    .await?;
    assert!(err.contains("invalid icon"), "{err}");

    // 6. `swarm.environment_info` includes `project_name` and `project_icon` inside a Project.
    let updated_a = ok(
        &env,
        &crewmate,
        "project.update_settings",
        json!({ "project_id": PROJECT, "name": "Alpha", "icon": "folder" }),
    )
    .await?;
    assert_eq!(updated_a["name"], "Alpha");
    let env_in_proj = ok(
        &env,
        &principal(Some(PROJECT_BOT), Some(PROJECT)),
        "swarm.environment_info",
        json!({}),
    )
    .await?;
    assert_eq!(env_in_proj["project_name"], "Alpha");
    assert_eq!(env_in_proj["project_icon"], "folder");
    let env_outside = ok(&env, &crewmate, "swarm.environment_info", json!({})).await?;
    assert_eq!(env_outside["project_name"], json!(null));
    assert_eq!(env_outside["project_icon"], json!(null));

    // 7. Non-coordinator Bot scoping & forged coordinator claim rejection.
    let regular_in_a = principal(Some(PROJECT_BOT), Some(PROJECT));
    let reg_list = ok(&env, &regular_in_a, "project.list", json!({})).await?;
    assert_eq!(reg_list["projects"].as_array().map(Vec::len), Some(1));
    assert_eq!(reg_list["projects"][0]["project_id"], PROJECT);
    // Regular Bot in proj_a can read/update proj_a, but NOT proj_b.
    let reg_get = ok(&env, &regular_in_a, "project.get_settings", json!({})).await?;
    assert_eq!(reg_get["name"], "Alpha");
    let reg_upd = ok(
        &env,
        &regular_in_a,
        "project.update_settings",
        json!({ "name": "Alpha Renamed" }),
    )
    .await?;
    assert_eq!(reg_upd["name"], "Alpha Renamed");
    let err = refused(
        &env,
        &regular_in_a,
        "project.get_settings",
        json!({ "project_id": "proj_b" }),
    )
    .await?;
    assert!(err.contains("outside this session's scope"), "{err}");
    let err = refused(
        &env,
        &regular_in_a,
        "project.update_settings",
        json!({ "project_id": "proj_b", "name": "Hijacked" }),
    )
    .await?;
    assert!(err.contains("only the coordinator"), "{err}");

    // Forged coordinator claim (manifest.coordinator == false) cannot read/update other Projects.
    let forged = McpSessionPrincipal {
        coordinator: true,
        ..principal(Some(OTHER), None)
    };
    let forged_list = ok(&env, &forged, "project.list", json!({})).await?;
    assert_eq!(
        forged_list["projects"].as_array().map(Vec::len),
        Some(0),
        "forged coordinator must not see pending or unattached projects: {forged_list}"
    );
    let err = refused(
        &env,
        &forged,
        "project.update_settings",
        json!({ "project_id": PROJECT, "name": "Forged" }),
    )
    .await?;
    assert!(err.contains("only the coordinator"), "{err}");

    Ok(())
}
