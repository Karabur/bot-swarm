//! Start-up move of Project Bots to global Bot workspaces (`bot_layout`).

use bs_proto::{
    BotId, BotManifest, ProjectId, ProjectManifest, SessionId, SessionKind, SessionState,
};
use bs_storage::{
    init_bot_workspace, migrate_to_global_bots, AppPaths, BotRecord, ConfigTrustVerifier,
    ProjectPaths, ProjectRecord, SessionRecord, StorageDb, StoredTrustStatus,
};
use std::path::{Path, PathBuf};

struct Env {
    _tmp: tempfile::TempDir,
    paths: AppPaths,
    db: StorageDb,
    project: ProjectId,
}

async fn env() -> anyhow::Result<Env> {
    let tmp = tempfile::tempdir()?;
    let home = std::fs::canonicalize(tmp.path())?.join(".bot-swarm");
    let paths = AppPaths::new(&home);
    paths.ensure_base_dirs().await?;
    let db = StorageDb::open_and_migrate(paths.state_db_path()).await?;
    let project = ProjectId::new("proj_workspace");
    Ok(Env {
        _tmp: tmp,
        paths,
        db,
        project,
    })
}

fn manifest(name: &str) -> BotManifest {
    BotManifest {
        id: None,
        name: name.to_owned(),
        role: None,
        harness: "claude".to_owned(),
        max_concurrent_sessions: 2,
        triggers: Vec::new(),
        allowed_secrets: Vec::new(),
        cli_mode: None,
        model: None,
        effort: None,
    }
}

impl Env {
    async fn add_project(&self, trusted: bool) -> anyhow::Result<PathBuf> {
        let project_paths = ProjectPaths::for_cloud(&self.paths, &self.project)?;
        let manifest = ProjectManifest {
            project_id: self.project.clone(),
            name: "Workspace".to_owned(),
            bots: Vec::new(),
            context: Vec::new(),
        };
        project_paths.init_project_workspace(&manifest).await?;
        let toml_path = project_paths.project_toml();
        if trusted {
            ConfigTrustVerifier::trust_file(&self.db, &toml_path, "test").await?;
        }
        self.db
            .projects()
            .upsert_project(&ProjectRecord {
                project_id: self.project.clone(),
                name: manifest.name.clone(),
                anchor_path: project_paths.config_root().to_string_lossy().into_owned(),
                repo_path: None,
                manifest,
                trust_status: if trusted {
                    StoredTrustStatus::Trusted
                } else {
                    StoredTrustStatus::PendingConfigTrust
                },
                updated_at_ms: 1,
            })
            .await?;
        Ok(toml_path)
    }

    /// A Bot in the old layout: `<home>/projects/<p>/bots/<slug>`, scoped to the Project.
    async fn add_project_bot(&self, slug: &str) -> anyhow::Result<PathBuf> {
        let dir = ProjectPaths::for_cloud(&self.paths, &self.project)?
            .bot_workspace(slug)?
            .root;
        let ws = init_bot_workspace(&dir, &manifest(slug), "# soul\n", "# agents\n").await?;
        ConfigTrustVerifier::trust_file(&self.db, &ws.bot_toml(), "test").await?;
        self.db
            .bots()
            .upsert_bot(&BotRecord {
                scope_project_id: Some(self.project.clone()),
                bot_id: BotId::new(format!("bot_{slug}")),
                workspace_path: dir.to_string_lossy().into_owned(),
                manifest: manifest(slug),
                trust_status: StoredTrustStatus::Trusted,
                paused: false,
                updated_at_ms: 1,
            })
            .await?;
        Ok(dir)
    }

    async fn project_manifest(&self) -> anyhow::Result<ProjectManifest> {
        let path = ProjectPaths::for_cloud(&self.paths, &self.project)?.project_toml();
        Ok(toml::from_str(&std::fs::read_to_string(path)?)?)
    }
}

async fn is_trusted(db: &StorageDb, path: &Path) -> bool {
    ConfigTrustVerifier::verify_file(db, path)
        .await
        .is_ok_and(|s| s.is_trusted())
}

#[tokio::test]
async fn trusted_project_bots_move_keep_trust_and_are_attached() -> anyhow::Result<()> {
    let env = env().await?;
    let project_toml = env.add_project(true).await?;
    let old_main = env.add_project_bot("main").await?;
    let old_reviewer = env.add_project_bot("reviewer").await?;

    let report = migrate_to_global_bots(&env.db, &env.paths).await?;
    assert_eq!(report.moved.len(), 2, "{report:?}");
    assert!(report.pending_trust.is_empty(), "{report:?}");

    for (old, slug) in [(&old_main, "main"), (&old_reviewer, "reviewer")] {
        let bot_id = BotId::new(format!("bot_{slug}"));
        let new_dir = env.paths.bot_dir(slug)?;
        assert!(!old.exists(), "old folder is gone");
        assert!(new_dir.join("SOUL.md").is_file(), "files moved");
        let global = env
            .db
            .bots()
            .get_bot(None, &bot_id)
            .await?
            .expect("global row");
        assert_eq!(global.workspace_path, new_dir.to_string_lossy());
        assert_eq!(global.trust_status, StoredTrustStatus::Trusted);
        assert!(env
            .db
            .bots()
            .get_bot(Some(&env.project), &bot_id)
            .await?
            .is_none());
        assert!(is_trusted(&env.db, &new_dir.join("bot.toml")).await);
        // The old pin is gone: a file put back at the old path is not trusted.
        assert!(
            ConfigTrustVerifier::get_trusted_hash(&env.db, &old.join("bot.toml"))
                .await?
                .is_none()
        );
    }

    let manifest = env.project_manifest().await?;
    assert_eq!(
        manifest.bots,
        vec![BotId::new("bot_main"), BotId::new("bot_reviewer")]
    );
    assert!(
        is_trusted(&env.db, &project_toml).await,
        "Core's rewrite of trusted content stays trusted"
    );
    let record = env
        .db
        .projects()
        .get_project(&env.project)
        .await?
        .expect("project");
    assert_eq!(record.manifest.bots.len(), 2);
    assert_eq!(record.trust_status, StoredTrustStatus::Trusted);

    // A second run changes nothing.
    let again = migrate_to_global_bots(&env.db, &env.paths).await?;
    assert!(again.is_empty(), "{again:?}");
    assert_eq!(env.project_manifest().await?.bots.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_changed_bot_toml_moves_but_waits_for_approval() -> anyhow::Result<()> {
    let env = env().await?;
    env.add_project(true).await?;
    let old = env.add_project_bot("main").await?;
    // Edited outside Bot Swarm after it was pinned.
    std::fs::write(
        old.join("bot.toml"),
        "name = \"main\"\nharness = \"codex\"\n",
    )?;

    let report = migrate_to_global_bots(&env.db, &env.paths).await?;
    let new_toml = env.paths.bot_dir("main")?.join("bot.toml");
    assert_eq!(report.moved.len(), 1);
    assert_eq!(report.pending_trust, vec![new_toml.clone()]);
    assert!(
        !is_trusted(&env.db, &new_toml).await,
        "never re-trusted silently"
    );
    let global = env
        .db
        .bots()
        .get_bot(None, &BotId::new("bot_main"))
        .await?
        .expect("global row");
    assert_eq!(global.trust_status, StoredTrustStatus::PendingConfigTrust);
    Ok(())
}

#[tokio::test]
async fn an_existing_target_is_never_overwritten() -> anyhow::Result<()> {
    let env = env().await?;
    env.add_project(true).await?;
    let old = env.add_project_bot("main").await?;
    let target = env.paths.bot_dir("main")?;
    std::fs::create_dir_all(&target)?;
    std::fs::write(target.join("SOUL.md"), "someone else")?;

    let report = migrate_to_global_bots(&env.db, &env.paths).await?;
    assert!(report.moved.is_empty());
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert!(old.join("bot.toml").is_file(), "old Bot stays");
    assert_eq!(
        std::fs::read_to_string(target.join("SOUL.md"))?,
        "someone else"
    );
    let scoped = env
        .db
        .bots()
        .get_bot(Some(&env.project), &BotId::new("bot_main"))
        .await?
        .expect("project row stays");
    assert_eq!(scoped.trust_status, StoredTrustStatus::Trusted);
    assert!(env.project_manifest().await?.bots.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_untrusted_project_toml_gets_the_bots_but_stays_pending() -> anyhow::Result<()> {
    let env = env().await?;
    let project_toml = env.add_project(false).await?;
    env.add_project_bot("main").await?;

    let report = migrate_to_global_bots(&env.db, &env.paths).await?;
    assert_eq!(report.attached.len(), 1);
    assert!(report.pending_trust.contains(&project_toml));
    assert_eq!(
        env.project_manifest().await?.bots,
        vec![BotId::new("bot_main")]
    );
    assert!(!is_trusted(&env.db, &project_toml).await);
    let record = env
        .db
        .projects()
        .get_project(&env.project)
        .await?
        .expect("project");
    assert_eq!(record.trust_status, StoredTrustStatus::PendingConfigTrust);
    Ok(())
}

#[tokio::test]
async fn global_bots_are_attached_once_to_projects_they_worked_in() -> anyhow::Result<()> {
    let env = env().await?;
    env.add_project(true).await?;
    let dir = env.paths.bot_dir("helper")?;
    init_bot_workspace(&dir, &manifest("helper"), "", "").await?;
    let bot_id = BotId::new("bot_helper");
    env.db
        .bots()
        .upsert_bot(&BotRecord {
            scope_project_id: None,
            bot_id: bot_id.clone(),
            workspace_path: dir.to_string_lossy().into_owned(),
            manifest: manifest("helper"),
            trust_status: StoredTrustStatus::Trusted,
            paused: false,
            updated_at_ms: 1,
        })
        .await?;
    env.db
        .sessions()
        .upsert_session(&SessionRecord {
            session_id: SessionId::new("sess_1"),
            project_id: Some(env.project.clone()),
            bot_id: Some(bot_id.clone()),
            kind: SessionKind::Chat,
            channel_key: None,
            origin_session_id: None,
            title: "chat".to_owned(),
            state: SessionState::Completed,
            worktree_path: None,
            worktree_branch: None,
            trigger_provenance: None,
            created_at_ms: 1,
            updated_at_ms: 1,
        })
        .await?;

    let report = migrate_to_global_bots(&env.db, &env.paths).await?;
    assert_eq!(report.attached, vec![(env.project.clone(), bot_id.clone())]);
    assert_eq!(env.project_manifest().await?.bots, vec![bot_id.clone()]);

    // Detached by the user later: a restart does not attach it again.
    let path = ProjectPaths::for_cloud(&env.paths, &env.project)?.project_toml();
    let mut manifest = env.project_manifest().await?;
    manifest.bots.clear();
    std::fs::write(&path, toml::to_string_pretty(&manifest)?)?;
    let again = migrate_to_global_bots(&env.db, &env.paths).await?;
    assert!(again.attached.is_empty(), "{again:?}");
    Ok(())
}
