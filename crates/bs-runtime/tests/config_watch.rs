//! `ConfigTrustMonitor`: pinned `bot.toml` / `project.toml` files edited outside Bot Swarm move
//! the Bot or Project to `PendingConfigTrust`, and back when the file returns to its trusted
//! content (`SEC-S2`, `T1.5`). Uses temp dirs only, never `~/.bot-swarm`.

use anyhow::{anyhow, Result};
use bs_core::{
    AllowAllV1PolicyGate, BoxFuture, CancellationToken, RegisteredProject, SessionExecutor,
    SessionScheduler, SessionTurnContext, SessionTurnResult, WorldHub,
};
use bs_proto::{
    BotId, BotManifest, BotState, NodeId, PolicyGate, ProjectId, ProjectManifest, WorldBot,
};
use bs_runtime::{ConfigTrustChange, ConfigTrustMonitor, ProjectRegistrar};
use bs_storage::{
    AppPaths, BotRecord, ConfigChangedEvent, ConfigFileKind, ConfigTrustVerifier, ProjectRecord,
    StorageDb, StoredTrustStatus,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(15);

struct NoopExecutor;

impl SessionExecutor for NoopExecutor {
    fn execute_turn(
        &self,
        _ctx: SessionTurnContext,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, bs_core::Result<SessionTurnResult>> {
        Box::pin(async { Ok(SessionTurnResult::completed("ok")) })
    }
}

struct Env {
    _tmp: tempfile::TempDir,
    db: StorageDb,
    world_hub: Arc<WorldHub>,
    scheduler: Arc<SessionScheduler>,
    bot_id: BotId,
    bot_dir: PathBuf,
    project_id: ProjectId,
    project_dir: PathBuf,
}

fn bot_manifest(id: &BotId) -> BotManifest {
    BotManifest {
        id: Some(id.clone()),
        name: "Watcher Bot".to_owned(),
        role: Some("Tester".to_owned()),
        harness: "cli:claude".to_owned(),
        max_concurrent_sessions: 1,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
        coordinator: false,
    }
}

/// Writes a trusted Bot (`bot.toml` pinned, record `Trusted`) in `dir` and registers it.
async fn add_trusted_bot(env_db: &StorageDb, dir: &Path, bot_id: &BotId) -> Result<BotRecord> {
    std::fs::create_dir_all(dir)?;
    let manifest = bot_manifest(bot_id);
    let bot_toml = dir.join("bot.toml");
    std::fs::write(&bot_toml, toml::to_string(&manifest)?)?;
    std::fs::write(dir.join("SOUL.md"), "# Soul\n")?;
    ConfigTrustVerifier::trust_file(env_db, &bot_toml, "user").await?;
    let rec = BotRecord {
        scope_project_id: None,
        bot_id: bot_id.clone(),
        workspace_path: dir.to_string_lossy().into_owned(),
        manifest,
        trust_status: StoredTrustStatus::Trusted,
        paused: false,
        updated_at_ms: 1,
    };
    env_db.bots().upsert_bot(&rec).await?;
    Ok(rec)
}

async fn setup() -> Result<Env> {
    let tmp = tempfile::tempdir()?;
    let paths = AppPaths::new(tmp.path().join("bshome"));
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;

    let bot_id = BotId::new("bot_watched");
    let bot_dir = paths.bots_dir().join("watched");
    let bot = add_trusted_bot(&db, &bot_dir, &bot_id).await?;

    let project_id = ProjectId::new("proj_watched");
    let project_dir = tmp.path().join("repo").join(".bot-swarm");
    std::fs::create_dir_all(&project_dir)?;
    let manifest = ProjectManifest {
        icon: None,
        project_id: project_id.clone(),
        name: "Watched Project".to_owned(),
        bots: Vec::new(),
        context: Vec::new(),
    };
    let project_toml = project_dir.join("project.toml");
    std::fs::write(&project_toml, toml::to_string(&manifest.config())?)?;
    std::fs::write(
        project_dir.join("project.settings.toml"),
        toml::to_string(&manifest.settings())?,
    )?;
    ConfigTrustVerifier::trust_file(&db, &project_toml, "user").await?;
    db.projects()
        .upsert_project(&ProjectRecord {
            project_id: project_id.clone(),
            name: manifest.name.clone(),
            anchor_path: project_dir.to_string_lossy().into_owned(),
            repo_path: Some(tmp.path().join("repo").to_string_lossy().into_owned()),
            manifest: manifest.clone(),
            trust_status: StoredTrustStatus::Trusted,
            updated_at_ms: 1,
        })
        .await?;

    let node_id = NodeId::new("node_test");
    let world_hub = Arc::new(WorldHub::with_local_node_id(node_id.clone()));
    world_hub.hydrate_from_storage(&db).await?;
    let policy_gate: Arc<dyn PolicyGate> = Arc::new(AllowAllV1PolicyGate::new(db.clone()));
    let scheduler = Arc::new(SessionScheduler::new(
        node_id,
        db.clone(),
        Arc::clone(&world_hub),
        policy_gate,
        Arc::new(NoopExecutor),
        Arc::new(bs_sandbox::WorktreeManager::new()),
    ));
    scheduler.register_bot(None, bot_id.clone(), bot.manifest, Some(bot_dir.clone()));
    scheduler.register_project(registration(&db, &project_id).await?);

    Ok(Env {
        _tmp: tmp,
        db,
        world_hub,
        scheduler,
        bot_id,
        bot_dir,
        project_id,
        project_dir,
    })
}

async fn registration(db: &StorageDb, project_id: &ProjectId) -> Result<RegisteredProject> {
    let rec = db
        .projects()
        .get_project(project_id)
        .await?
        .ok_or_else(|| anyhow!("project missing"))?;
    Ok(to_registration(rec))
}

fn to_registration(rec: ProjectRecord) -> RegisteredProject {
    RegisteredProject {
        project_id: rec.project_id,
        name: rec.name,
        manifest: rec.manifest,
        repo_root: rec.repo_path.map(PathBuf::from),
        worktrees_base_dir: None,
    }
}

fn registrar() -> ProjectRegistrar {
    Arc::new(|rec| Box::pin(async move { to_registration(rec) }))
}

async fn bot_status(env: &Env, bot_id: &BotId) -> Result<StoredTrustStatus> {
    Ok(env
        .db
        .bots()
        .get_bot(None, bot_id)
        .await?
        .ok_or_else(|| anyhow!("bot missing"))?
        .trust_status)
}

async fn project_status(env: &Env) -> Result<StoredTrustStatus> {
    Ok(env
        .db
        .projects()
        .get_project(&env.project_id)
        .await?
        .ok_or_else(|| anyhow!("project missing"))?
        .trust_status)
}

fn world_bot(env: &Env, bot_id: &BotId) -> Option<WorldBot> {
    env.world_hub
        .snapshot()
        .bots
        .into_iter()
        .find(|b| &b.id == bot_id)
}

fn world_project_pending(env: &Env) -> Option<bool> {
    env.world_hub
        .snapshot()
        .projects
        .into_iter()
        .find(|p| p.id == env.project_id)
        .map(|p| p.pending_config_trust)
}

/// Polls `check` until it returns `true` or [`WAIT`] passes.
async fn wait_until<F, Fut>(what: &str, mut check: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if check().await? {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn append(path: &Path, extra: &str) -> Result<Vec<u8>> {
    let original = std::fs::read(path)?;
    let mut changed = original.clone();
    changed.extend_from_slice(extra.as_bytes());
    std::fs::write(path, changed)?;
    Ok(original)
}

#[tokio::test]
async fn watcher_marks_an_externally_edited_bot_pending_and_restores_it() -> Result<()> {
    let env = setup().await?;
    let monitor = ConfigTrustMonitor::start(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    )
    .await?;
    let bot_dir = std::fs::canonicalize(&env.bot_dir)?;
    assert!(
        monitor.watched_dirs().contains(&bot_dir),
        "{:?}",
        monitor.watched_dirs()
    );
    // Let the OS watcher settle before the edit (FSEvents starts asynchronously).
    tokio::time::sleep(Duration::from_millis(300)).await;

    let bot_toml = env.bot_dir.join("bot.toml");
    let original = append(&bot_toml, "\n[[triggers]]\nkind = \"timer\"\n")?;
    // The status is stored first, then the Bot is unregistered and the World Graph told.
    wait_until("bot pending", || async {
        Ok(
            bot_status(&env, &env.bot_id).await? == StoredTrustStatus::PendingConfigTrust
                && !env.scheduler.is_bot_registered(None, &env.bot_id)
                && world_bot(&env, &env.bot_id).map(|b| b.state)
                    == Some(BotState::PendingConfigTrust),
        )
    })
    .await?;
    assert!(!env.scheduler.is_bot_registered(None, &env.bot_id));
    // The edited file is offered for review with the hash now on disk.
    let untrusted = bs_runtime::list_untrusted_config_files(&env.db).await?;
    let entry = untrusted
        .iter()
        .find(|f| f.kind == "bot.toml")
        .ok_or_else(|| anyhow::anyhow!("bot.toml is not listed: {untrusted:?}"))?;
    assert_eq!(
        entry.sha256,
        bs_storage::ConfigTrustVerifier::sha256_canonical_hex(&std::fs::read(&bot_toml)?)
    );
    assert_eq!(
        world_bot(&env, &env.bot_id).map(|b| b.state),
        Some(BotState::PendingConfigTrust)
    );
    let audit = env
        .db
        .audit()
        .list_audit_logs(None, Some("config_trust.pending"))
        .await?;
    assert!(
        audit
            .iter()
            .any(|a| a.actor == bs_runtime::config_watch::CONFIG_WATCH_ACTOR
                && a.details["reason"] == "changed_on_disk"),
        "{audit:?}"
    );

    // Back to the approved bytes: the Bot is trusted and registered again.
    std::fs::write(&bot_toml, original)?;
    wait_until("bot restored", || async {
        Ok(
            bot_status(&env, &env.bot_id).await? == StoredTrustStatus::Trusted
                && env.scheduler.is_bot_registered(None, &env.bot_id)
                && world_bot(&env, &env.bot_id).map(|b| b.state) == Some(BotState::Idle),
        )
    })
    .await?;
    assert!(env.scheduler.is_bot_registered(None, &env.bot_id));
    assert_eq!(
        world_bot(&env, &env.bot_id).map(|b| b.state),
        Some(BotState::Idle)
    );
    Ok(())
}

#[tokio::test]
async fn watcher_marks_an_externally_edited_project_pending_and_restores_it() -> Result<()> {
    let env = setup().await?;
    let _monitor = ConfigTrustMonitor::start(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let project_toml = env.project_dir.join("project.toml");
    let original = append(&project_toml, "\n# edited by git pull\n")?;
    wait_until("project pending", || async {
        Ok(
            project_status(&env).await? == StoredTrustStatus::PendingConfigTrust
                && !env.scheduler.is_project_registered(&env.project_id)
                && world_project_pending(&env) == Some(true),
        )
    })
    .await?;
    assert!(!env.scheduler.is_project_registered(&env.project_id));
    assert_eq!(world_project_pending(&env), Some(true));

    std::fs::write(&project_toml, original)?;
    wait_until("project restored", || async {
        Ok(project_status(&env).await? == StoredTrustStatus::Trusted
            && env.scheduler.is_project_registered(&env.project_id)
            && world_project_pending(&env) == Some(false))
    })
    .await?;
    assert!(env.scheduler.is_project_registered(&env.project_id));
    assert_eq!(world_project_pending(&env), Some(false));
    Ok(())
}

#[tokio::test]
async fn watcher_follows_bots_added_after_start() -> Result<()> {
    let env = setup().await?;
    let monitor = ConfigTrustMonitor::start(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    )
    .await?;

    let new_id = BotId::new("bot_late");
    let new_dir = env.bot_dir.parent().unwrap_or(&env.bot_dir).join("late");
    let rec = add_trusted_bot(&env.db, &new_dir, &new_id).await?;
    // The save path upserts the Bot into the World Graph; the monitor follows that.
    env.scheduler
        .register_bot(None, new_id.clone(), rec.manifest, Some(new_dir.clone()));
    let canonical = std::fs::canonicalize(&new_dir)?;
    wait_until("new bot watched", || {
        let watched = monitor.watched_dirs().contains(&canonical);
        async move { Ok(watched) }
    })
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;

    append(&new_dir.join("bot.toml"), "\nharness = \"cli:codex\"\n")?;
    wait_until("late bot pending", || async {
        Ok(bot_status(&env, &new_id).await? == StoredTrustStatus::PendingConfigTrust)
    })
    .await?;
    // The first Bot is untouched.
    assert_eq!(
        bot_status(&env, &env.bot_id).await?,
        StoredTrustStatus::Trusted
    );
    Ok(())
}

/// Edits made while the app was not running are found by the startup check.
#[tokio::test]
async fn startup_check_finds_edits_made_while_the_app_was_closed() -> Result<()> {
    let env = setup().await?;
    append(&env.bot_dir.join("bot.toml"), "\n# offline edit\n")?;
    let monitor = ConfigTrustMonitor::new(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    );
    assert_eq!(
        monitor.reconcile_all().await,
        vec![ConfigTrustChange::MarkedPending]
    );
    assert_eq!(
        bot_status(&env, &env.bot_id).await?,
        StoredTrustStatus::PendingConfigTrust
    );
    // Nothing changed since: a second check does nothing.
    assert!(monitor.reconcile_all().await.is_empty());
    Ok(())
}

/// `SOUL.md` / `AGENTS.md` are not hash-pinned: Bots may edit their own workspaces.
#[tokio::test]
async fn persona_file_edits_do_not_change_trust() -> Result<()> {
    let env = setup().await?;
    let monitor = ConfigTrustMonitor::new(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    );
    monitor.sync_watches().await?;
    let soul = env.bot_dir.join("SOUL.md");
    append(&soul, "I changed my mind.\n")?;
    let change = monitor
        .handle_event(&ConfigChangedEvent {
            path: soul,
            kind: ConfigFileKind::SoulMd,
            observed_at_ms: 0,
        })
        .await;
    assert_eq!(change, ConfigTrustChange::Unchanged);
    assert_eq!(
        bot_status(&env, &env.bot_id).await?,
        StoredTrustStatus::Trusted
    );
    assert!(env.scheduler.is_bot_registered(None, &env.bot_id));

    // The same handler does react to bot.toml.
    let bot_toml = env.bot_dir.join("bot.toml");
    append(&bot_toml, "\n# edit\n")?;
    let change = monitor
        .handle_event(&ConfigChangedEvent {
            path: bot_toml,
            kind: ConfigFileKind::BotToml,
            observed_at_ms: 0,
        })
        .await;
    assert_eq!(change, ConfigTrustChange::MarkedPending);
    Ok(())
}

fn world_project_name(env: &Env) -> Option<String> {
    env.world_hub
        .snapshot()
        .projects
        .into_iter()
        .find(|p| p.id == env.project_id)
        .map(|p| p.name)
}

async fn audit_kinds(env: &Env) -> Result<Vec<String>> {
    Ok(env
        .db
        .audit()
        .query_audit_logs(&bs_storage::AuditLogQuery {
            limit: 500,
            ..Default::default()
        })
        .await?
        .into_iter()
        .map(|row| row.action_kind)
        .collect())
}

/// `project.settings.toml` is not pinned: a Bot's edit (rename, attach a Bot) applies at once
/// without touching trust; an invalid edit is ignored and the last good settings stay.
#[tokio::test]
async fn a_bot_edit_of_project_settings_applies_live_and_an_invalid_one_is_ignored() -> Result<()> {
    let env = setup().await?;
    let _monitor = ConfigTrustMonitor::start(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!env
        .scheduler
        .bot_attached_to_project(&env.project_id, &env.bot_id));

    let settings = env.project_dir.join("project.settings.toml");
    std::fs::write(
        &settings,
        "name = \"Renamed by a Bot\"\nicon = \"rocket\"\nbots = [\"bot_watched\"]\n",
    )?;
    wait_until("settings applied", || async {
        Ok(
            world_project_name(&env).as_deref() == Some("Renamed by a Bot")
                && env
                    .scheduler
                    .bot_attached_to_project(&env.project_id, &env.bot_id),
        )
    })
    .await?;
    let record = env
        .db
        .projects()
        .get_project(&env.project_id)
        .await?
        .ok_or_else(|| anyhow!("project missing"))?;
    assert_eq!(record.name, "Renamed by a Bot");
    assert_eq!(record.manifest.icon.as_deref(), Some("rocket"));
    assert_eq!(record.manifest.bots, vec![env.bot_id.clone()]);
    assert_eq!(record.trust_status, StoredTrustStatus::Trusted);
    assert!(env.scheduler.is_project_registered(&env.project_id));
    assert!(audit_kinds(&env)
        .await?
        .contains(&"project.settings_changed".to_owned()));

    // An unknown Bot, then a file that does not parse: both ignored, last good stays.
    for bad in [
        "name = \"Sneaky\"\nbots = [\"bot_nobody\"]\n",
        "name = [not toml\n",
        "name = \"  \"\n",
    ] {
        let before = audit_kinds(&env)
            .await?
            .iter()
            .filter(|k| k.as_str() == "project.settings_invalid")
            .count();
        std::fs::write(&settings, bad)?;
        wait_until("invalid settings audited", || async {
            Ok(audit_kinds(&env)
                .await?
                .iter()
                .filter(|k| k.as_str() == "project.settings_invalid")
                .count()
                > before)
        })
        .await?;
        assert_eq!(
            world_project_name(&env).as_deref(),
            Some("Renamed by a Bot")
        );
        assert!(env
            .scheduler
            .bot_attached_to_project(&env.project_id, &env.bot_id));
        assert_eq!(project_status(&env).await?, StoredTrustStatus::Trusted);
    }
    Ok(())
}

/// Settings edited while the app was closed are applied by the startup check.
#[tokio::test]
async fn startup_check_applies_project_settings_edited_while_closed() -> Result<()> {
    let env = setup().await?;
    std::fs::write(
        env.project_dir.join("project.settings.toml"),
        "name = \"Offline Name\"\n",
    )?;
    let monitor = ConfigTrustMonitor::new(
        env.db.clone(),
        Arc::clone(&env.world_hub),
        Arc::clone(&env.scheduler),
        registrar(),
    );
    assert_eq!(
        monitor.reconcile_all().await,
        vec![ConfigTrustChange::SettingsApplied]
    );
    assert_eq!(world_project_name(&env).as_deref(), Some("Offline Name"));
    assert!(monitor.reconcile_all().await.is_empty());
    Ok(())
}
