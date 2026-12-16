//! The trigger host loads the triggers of trusted Bots, fires them, and drops them when a Bot
//! stops being trusted (`T4.1`, `SEC-S2`).

use anyhow::{anyhow, Result};
use bs_core::{
    AllowAllV1PolicyGate, BoxFuture, CancellationToken, Clock, ManualTestClock, SessionExecutor,
    SessionScheduler, SessionTurnContext, SessionTurnResult, TriggerScheduler, WorldHub,
};
use bs_proto::{
    ActivityKind, BotId, BotManifest, BotState, NodeId, PolicyGate, SessionKind, WorldBot,
};
use bs_runtime::trigger_host::{BotTriggerSync, TriggerHost, TriggerHostOptions};
use bs_storage::{BotRecord, ConfigTrustVerifier, StorageDb, StoredTrustStatus};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BOT: &str = "bot_cron";
const BOT_TOML: &str = r#"
name = "CronBot"
harness = "claude"

[[triggers]]
id = "every_minute"
kind = "timer"
interval_sec = 60
action = { session_prompt = "Run the minute check" }

[[triggers]]
id = "on_start"
kind = "environment"
event = "app_started"
action = { session_prompt = "Say hello on start" }
"#;

/// Records the prompt of every turn.
struct RecordingExecutor {
    prompts: Mutex<Vec<String>>,
}

impl SessionExecutor for RecordingExecutor {
    fn execute_turn(
        &self,
        ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        self.prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(ctx.input_prompt.clone());
        Box::pin(async move { Ok(SessionTurnResult::completed("ok")) })
    }
}

impl RecordingExecutor {
    fn prompts(&self) -> Vec<String> {
        self.prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

async fn wait_for_prompts(exec: &RecordingExecutor, count: usize) -> Result<Vec<String>> {
    for _ in 0..200 {
        let prompts = exec.prompts();
        if prompts.len() >= count {
            return Ok(prompts);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Err(anyhow!("expected {count} turns, saw {:?}", exec.prompts()))
}

fn world_bot(node: &NodeId, state: BotState) -> WorldBot {
    WorldBot {
        id: BotId::new(BOT),
        node_id: node.clone(),
        project_id: None,
        name: "CronBot".to_owned(),
        role: None,
        state,
        activity: ActivityKind::Idle,
        paused: false,
        project_ids: Vec::new(),
        coordinator: false,
    }
}

#[tokio::test]
async fn trusted_bot_triggers_fire_and_are_dropped_when_the_bot_goes_pending() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let node_id = NodeId::new("node_test");
    let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    let gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let exec = Arc::new(RecordingExecutor {
        prompts: Mutex::new(Vec::new()),
    });
    let sessions = Arc::new(SessionScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&hub),
        Arc::clone(&gate),
        Arc::clone(&exec) as Arc<dyn SessionExecutor>,
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));

    // A trusted Bot whose bot.toml has a timer and an app-start trigger.
    let workspace = dir.path().join("bots").join("cron");
    std::fs::create_dir_all(&workspace)?;
    let bot_toml = workspace.join("bot.toml");
    std::fs::write(&bot_toml, BOT_TOML)?;
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
    let manifest: BotManifest = toml::from_str(BOT_TOML)?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id: BotId::new(BOT),
            workspace_path: workspace.to_string_lossy().into_owned(),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    sessions.register_bot(None, BotId::new(BOT), manifest, Some(workspace.clone()));

    let clock = Arc::new(ManualTestClock::new(1_767_225_600_000));
    let paused = Arc::new(AtomicBool::new(false));
    let timers = Arc::new(TriggerScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&sessions),
        Arc::clone(&gate),
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&paused),
    ));
    let host = TriggerHost::with_timer_scheduler(
        node_id.clone(),
        db.clone(),
        Arc::clone(&hub),
        Arc::clone(&sessions),
        gate,
        paused,
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&timers),
    );

    // Start loads the Bot and fires its app-start trigger.
    host.start(TriggerHostOptions {
        run_timer_loop: false,
        watch_os_events: false,
    })
    .await;
    let prompts = wait_for_prompts(&exec, 1).await?;
    assert!(prompts[0].contains("Say hello on start"), "{prompts:?}");

    // The timer fires once its minute has passed.
    assert!(timers.tick().await?.is_empty());
    clock.advance_ms(61_000);
    let started = timers.tick().await?;
    assert_eq!(started.len(), 1);
    let prompts = wait_for_prompts(&exec, 2).await?;
    assert!(prompts[1].contains("Run the minute check"), "{prompts:?}");
    let session = db
        .sessions()
        .get_session(&started[0])
        .await?
        .ok_or_else(|| anyhow!("no session"))?;
    assert_eq!(session.kind, SessionKind::Automation);

    // The file is edited outside Bot Swarm and the config monitor marks the Bot pending. The
    // host follows the World Graph change and drops the triggers.
    std::fs::write(&bot_toml, format!("{BOT_TOML}\n# edited\n"))?;
    db.bots()
        .update_trust_status(
            None,
            &BotId::new(BOT),
            StoredTrustStatus::PendingConfigTrust,
            2,
        )
        .await?;
    hub.upsert_bot(world_bot(&node_id, BotState::PendingConfigTrust));
    let mut dropped = false;
    for _ in 0..100 {
        clock.advance_ms(61_000);
        if timers.tick().await?.is_empty() {
            dropped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(dropped, "the pending Bot's timer still fires");
    clock.advance_ms(61_000);
    assert!(timers.tick().await?.is_empty());

    // Even if asked directly, a Bot whose file is not trusted gets no triggers.
    db.bots()
        .update_trust_status(None, &BotId::new(BOT), StoredTrustStatus::Trusted, 3)
        .await?;
    assert_eq!(
        host.sync_bot(None, &BotId::new(BOT)).await,
        BotTriggerSync::Removed
    );
    clock.advance_ms(61_000);
    assert!(timers.tick().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_saved_file_in_a_trusted_project_starts_the_bots_fs_changed_automation() -> Result<()> {
    use bs_proto::{ProjectId, ProjectManifest};
    use bs_storage::ProjectRecord;

    const FS_BOT_TOML: &str = r#"
name = "Watcher"
harness = "claude"

[[triggers]]
id = "on_save"
kind = "environment"
event = "fs.changed"
action = { session_prompt = "Files changed in the project" }
"#;
    let dir = tempfile::tempdir()?;
    let db = StorageDb::open_and_migrate(dir.path().join("state.db")).await?;
    let node_id = NodeId::new("node_fs");
    let hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    let gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let exec = Arc::new(RecordingExecutor {
        prompts: Mutex::new(Vec::new()),
    });
    let sessions = Arc::new(SessionScheduler::new(
        node_id.clone(),
        db.clone(),
        Arc::clone(&hub),
        Arc::clone(&gate),
        Arc::clone(&exec) as Arc<dyn SessionExecutor>,
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));

    // A trusted Project with a repository, and a Bot of that Project with an fs.changed trigger.
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src"))?;
    std::fs::create_dir_all(repo.join("target"))?;
    let project_id = ProjectId::new("proj_watch");
    db.projects()
        .upsert_project(&ProjectRecord {
            project_id: project_id.clone(),
            name: "Watch".to_owned(),
            anchor_path: repo.join(".bot-swarm").to_string_lossy().into_owned(),
            repo_path: Some(repo.to_string_lossy().into_owned()),
            manifest: ProjectManifest {
                icon: None,
                project_id: project_id.clone(),
                name: "Watch".to_owned(),
                bots: Vec::new(),
                context: Vec::new(),
            },
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;
    let workspace = dir.path().join("bots").join("watcher");
    std::fs::create_dir_all(&workspace)?;
    let bot_toml = workspace.join("bot.toml");
    std::fs::write(&bot_toml, FS_BOT_TOML)?;
    ConfigTrustVerifier::trust_file(&db, &bot_toml, "user").await?;
    let manifest: BotManifest = toml::from_str(FS_BOT_TOML)?;
    db.bots()
        .upsert_bot(&BotRecord {
            scope_project_id: Some(project_id.clone()),
            bot_id: BotId::new("bot_watcher"),
            workspace_path: workspace.to_string_lossy().into_owned(),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    sessions.register_bot(
        Some(project_id.clone()),
        BotId::new("bot_watcher"),
        manifest,
        Some(workspace),
    );

    let host = TriggerHost::new(
        node_id,
        db,
        hub,
        sessions,
        gate,
        Arc::new(AtomicBool::new(false)),
    );
    host.start(TriggerHostOptions {
        run_timer_loop: false,
        watch_os_events: true,
    })
    .await;
    let root = std::fs::canonicalize(&repo)?;
    assert_eq!(host.watched_project_roots(), vec![root]);
    // Let FSEvents start before the edits.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // A build output change fires nothing; a source change fires once after the quiet window.
    std::fs::write(repo.join("target").join("out.bin"), b"x")?;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    assert!(exec.prompts().is_empty(), "{:?}", exec.prompts());
    std::fs::write(repo.join("src").join("a.rs"), "fn main() {}")?;
    std::fs::write(repo.join("src").join("b.rs"), "fn b() {}")?;
    let mut prompts = Vec::new();
    for _ in 0..100 {
        prompts = exec.prompts();
        if !prompts.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(
        prompts[0].contains("Files changed in the project"),
        "{prompts:?}"
    );
    Ok(())
}
