//! Start-up migration to global Bots.
//!
//! Bots are independent of Projects: a Bot workspace lives in `<home>/bots/<slug>/`, its
//! registry row is global (`scope_project_id = ''`), and each Project lists the Bots it includes
//! in its `project.toml` `bots`. Older installs seeded Bots inside a cloud-anchored Project
//! (`<home>/projects/<project_id>/bots/<slug>/`, scoped to that Project). This module moves those
//! Bots to the global layout and attaches each one to its old Project.
//!
//! Rules:
//! - Only Bots of cloud-anchored Projects move. Bots in a repository's `.bot-swarm/bots/` stay
//!   Project-scoped (they belong to the repository).
//! - A target folder that exists already is never overwritten: the old Bot stays where it is,
//!   Project-scoped, and a warning is logged.
//! - Config trust follows the content: a moved `bot.toml` keeps its trust only when the Bot was
//!   trusted and the file's hash equals the pinned hash. Otherwise it waits for approval, the
//!   same as any changed config. A `project.toml` that Core rewrites to add `bots` is pinned again
//!   only when it was trusted before the rewrite.
//! - Running it again does nothing (each step checks what is on disk and in the registry), and
//!   a run that stopped half-way finishes the next time.

use crate::config_trust::{ConfigTrustVerifier, TrustStatus};
use crate::db::StorageDb;
use crate::error::Result;
use crate::repos::{BotRecord, NewAuditLog, ProjectRecord, StoredTrustStatus};
use crate::workspace_layout::{atomic_write_file_sync, AppPaths};
use bs_proto::{BotId, ProjectId, ProjectManifest};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Audit actor of every trust change this migration makes.
pub const BOT_LAYOUT_MIGRATION_ACTOR: &str = "core:bot_layout_migration";

/// Marker file: the one-time attach of global Bots to the Projects they already worked in ran.
const SESSION_ATTACH_MARKER: &str = ".global-bots-v1";

/// What [`migrate_to_global_bots`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotLayoutReport {
    /// Bots moved to `<home>/bots/<slug>/` (with their old Project).
    pub moved: Vec<(ProjectId, BotId)>,
    /// Bots left Project-scoped, with the reason.
    pub kept: Vec<(ProjectId, BotId, String)>,
    /// Bots added to a Project's `bots` list.
    pub attached: Vec<(ProjectId, BotId)>,
    /// Config files that now wait for the user's approval.
    pub pending_trust: Vec<PathBuf>,
}

impl BotLayoutReport {
    /// `true` when the run changed nothing.
    pub fn is_empty(&self) -> bool {
        self.moved.is_empty()
            && self.kept.is_empty()
            && self.attached.is_empty()
            && self.pending_trust.is_empty()
    }
}

/// Moves the Bots of cloud-anchored Projects to global Bot workspaces and attaches them to their
/// Projects. Call it at start-up, after the database migrations and before anything loads Bots.
pub async fn migrate_to_global_bots(db: &StorageDb, paths: &AppPaths) -> Result<BotLayoutReport> {
    let mut report = BotLayoutReport::default();
    let mut attach: BTreeMap<ProjectId, BTreeSet<BotId>> = BTreeMap::new();

    for bot in db.bots().list_all_bots().await? {
        let Some(project_id) = bot.scope_project_id.clone() else {
            continue;
        };
        let Some(slug) = cloud_bot_slug(paths, &project_id, &bot.workspace_path) else {
            continue;
        };
        match move_bot(db, paths, &bot, &project_id, &slug, &mut report).await {
            Ok(true) => {
                report.moved.push((project_id.clone(), bot.bot_id.clone()));
                attach.entry(project_id).or_default().insert(bot.bot_id);
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(project_id = %project_id, bot_id = %bot.bot_id, error = %err, "could not move the Bot to the global Bot folder; it stays in its Project");
                report
                    .kept
                    .push((project_id, bot.bot_id, format!("move failed: {err}")));
            }
        }
    }

    // Before this layout, a global Bot could work in any Project. Attach each global Bot once to
    // the Projects it already has sessions in, so those sessions keep working.
    let marker = paths.home_dir().join(SESSION_ATTACH_MARKER);
    if !marker.exists() {
        for (project_id, bot_id) in global_bots_with_project_sessions(db).await? {
            attach.entry(project_id).or_default().insert(bot_id);
        }
    }

    for (project_id, bots) in attach {
        if let Err(err) = attach_bots(db, &project_id, &bots, &mut report).await {
            tracing::warn!(project_id = %project_id, error = %err, "could not attach Bots to the Project");
        }
    }

    if !marker.exists() {
        let marker_path = marker.clone();
        tokio::task::spawn_blocking(move || {
            atomic_write_file_sync(
                &marker_path,
                b"global bots: attached by existing sessions\n",
            )
        })
        .await??;
    }
    if !report.is_empty() {
        tracing::info!(
            moved = report.moved.len(),
            kept = report.kept.len(),
            attached = report.attached.len(),
            pending_trust = report.pending_trust.len(),
            "moved Project Bots to global Bot workspaces"
        );
    }
    Ok(report)
}

/// The slug of a Bot whose workspace is `<home>/projects/<project_id>/bots/<slug>`.
fn cloud_bot_slug(paths: &AppPaths, project_id: &ProjectId, workspace: &str) -> Option<String> {
    let bots_dir = paths.project_dir(project_id).ok()?.join("bots");
    let workspace = Path::new(workspace);
    let parent = workspace.parent()?;
    let same_parent = parent == bots_dir
        || match (
            std::fs::canonicalize(parent),
            std::fs::canonicalize(&bots_dir),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
    if !same_parent {
        return None;
    }
    let slug = workspace.file_name()?.to_str()?.to_owned();
    paths.bot_dir(&slug).ok().map(|_| slug)
}

/// Moves one Bot. `Ok(true)`: it is now global. `Ok(false)`: it stays (reason in `report`).
async fn move_bot(
    db: &StorageDb,
    paths: &AppPaths,
    bot: &BotRecord,
    project_id: &ProjectId,
    slug: &str,
    report: &mut BotLayoutReport,
) -> Result<bool> {
    let old_dir = PathBuf::from(&bot.workspace_path);
    let new_dir = paths.bot_dir(slug)?;
    let global = db.bots().get_bot(None, &bot.bot_id).await?;
    let old_exists = old_dir.is_dir();
    let new_exists = new_dir.exists();

    let mut keep = |reason: String| {
        tracing::warn!(project_id = %project_id, bot_id = %bot.bot_id, old = %old_dir.display(), new = %new_dir.display(), reason = %reason, "Bot stays in its Project folder");
        report
            .kept
            .push((project_id.clone(), bot.bot_id.clone(), reason));
        Ok(false)
    };
    let resumed = match (old_exists, new_exists) {
        (true, false) if global.is_none() => false,
        (true, _) => {
            return keep(match global {
                Some(_) => format!("a global Bot `{}` exists already", bot.bot_id),
                None => format!("`{}` exists already", new_dir.display()),
            })
        }
        // A run that stopped after the folder move: finish it.
        (false, true)
            if global
                .as_ref()
                .is_none_or(|g| Path::new(&g.workspace_path) == new_dir) =>
        {
            true
        }
        (false, true) => {
            return keep(format!(
                "the workspace is missing and `{}` belongs to another Bot",
                new_dir.display()
            ))
        }
        (false, false) => return keep("the workspace folder is missing".to_owned()),
    };

    // The pin of the old `bot.toml`, read before the move (its key is the canonical path).
    let old_toml = canonical_or_lexical(&old_dir.join("bot.toml"));
    let old_pin = ConfigTrustVerifier::get_trusted_hash(db, &old_toml).await?;

    if !resumed {
        let (from, to, bots_dir) = (old_dir.clone(), new_dir.clone(), paths.bots_dir());
        tokio::task::spawn_blocking(move || -> Result<()> {
            crate::fs_perms::create_private_dir_all(&bots_dir)?;
            std::fs::rename(&from, &to)?;
            Ok(())
        })
        .await??;
    }

    let new_toml = new_dir.join("bot.toml");
    let new_sha = {
        let path = new_toml.clone();
        tokio::task::spawn_blocking(move || std::fs::read(&path))
            .await?
            .ok()
            .map(|bytes| ConfigTrustVerifier::sha256_canonical_hex(&bytes))
    };
    // Already global from an earlier, interrupted run: keep the trust it has.
    let already_trusted = match &global {
        Some(g) => g.trust_status == StoredTrustStatus::Trusted,
        None => false,
    } && ConfigTrustVerifier::verify_file(db, &new_toml)
        .await
        .is_ok_and(|s| s.is_trusted());
    let unchanged = bot.trust_status == StoredTrustStatus::Trusted
        && matches!((&old_pin, &new_sha), (Some(pin), Some(sha)) if &pin.sha256_hex == sha);
    let trusted = already_trusted || unchanged;
    if unchanged && !already_trusted {
        if let Some(sha) = &new_sha {
            ConfigTrustVerifier::trust_reviewed_hash(
                db,
                &new_toml,
                sha,
                BOT_LAYOUT_MIGRATION_ACTOR,
            )
            .await?;
        }
    }
    if !trusted {
        report.pending_trust.push(new_toml.clone());
        audit_pending(db, &new_toml, new_sha.as_deref()).await;
    }

    let mut record = global.unwrap_or_else(|| bot.clone());
    record.scope_project_id = None;
    record.workspace_path = new_dir.to_string_lossy().into_owned();
    record.trust_status = if trusted {
        StoredTrustStatus::Trusted
    } else {
        StoredTrustStatus::PendingConfigTrust
    };
    record.paused = record.paused || bot.paused;
    record.updated_at_ms = chrono::Utc::now().timestamp_millis();
    db.bots().upsert_bot(&record).await?;
    db.bots().delete_bot(Some(project_id), &bot.bot_id).await?;
    if old_pin.is_some() {
        ConfigTrustVerifier::revoke_trust(db, &old_toml, BOT_LAYOUT_MIGRATION_ACTOR).await?;
    }
    tracing::info!(project_id = %project_id, bot_id = %bot.bot_id, workspace = %new_dir.display(), trusted, "moved Bot to the global Bot folder");
    Ok(true)
}

/// `(project_id, bot_id)` of sessions whose Bot is global (no Bot of that id in the Project).
async fn global_bots_with_project_sessions(db: &StorageDb) -> Result<Vec<(ProjectId, BotId)>> {
    let pairs: Vec<(String, String)> = db
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT s.project_id, s.bot_id FROM sessions s
                 WHERE s.project_id IS NOT NULL AND s.project_id != ''
                   AND s.bot_id IS NOT NULL AND s.bot_id != ''
                   AND EXISTS (SELECT 1 FROM bots g
                               WHERE g.scope_project_id = '' AND g.bot_id = s.bot_id)
                   AND NOT EXISTS (SELECT 1 FROM bots p
                                   WHERE p.scope_project_id = s.project_id AND p.bot_id = s.bot_id)
                   AND EXISTS (SELECT 1 FROM projects pr WHERE pr.project_id = s.project_id)",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(pairs
        .into_iter()
        .filter_map(|(p, b)| Some((ProjectId::from_str(&p).ok()?, BotId::from_str(&b).ok()?)))
        .collect())
}

/// Adds `bots` to the Project's `project.toml` and registry row.
async fn attach_bots(
    db: &StorageDb,
    project_id: &ProjectId,
    bots: &BTreeSet<BotId>,
    report: &mut BotLayoutReport,
) -> Result<()> {
    let Some(record) = db.projects().get_project(project_id).await? else {
        tracing::warn!(project_id = %project_id, "cannot attach Bots: the Project is not registered");
        return Ok(());
    };
    let path = PathBuf::from(&record.anchor_path).join("project.toml");
    let text = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || std::fs::read_to_string(path)).await?
    };
    let text = match text {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!(project_id = %project_id, path = %path.display(), error = %err, "cannot attach Bots: project.toml is not readable");
            return Ok(());
        }
    };
    let mut manifest: ProjectManifest = match toml::from_str(&text) {
        Ok(manifest) => manifest,
        Err(err) => {
            tracing::warn!(project_id = %project_id, path = %path.display(), error = %err, "cannot attach Bots: project.toml does not parse");
            return Ok(());
        }
    };
    let added: Vec<BotId> = bots
        .iter()
        .filter(|b| !manifest.has_bot(b))
        .cloned()
        .collect();
    if added.is_empty() {
        return Ok(());
    }
    // Trust is decided on the file as it is now: Core's rewrite keeps trust only for trusted content.
    let was_trusted = record.trust_status == StoredTrustStatus::Trusted
        && matches!(
            ConfigTrustVerifier::verify_file(db, &path).await?,
            TrustStatus::Trusted { .. }
        );
    manifest.bots.extend(added.iter().cloned());
    let new_text = toml::to_string_pretty(&manifest)?;
    {
        let path = path.clone();
        tokio::task::spawn_blocking(move || atomic_write_file_sync(&path, new_text.as_bytes()))
            .await??;
    }
    if was_trusted {
        ConfigTrustVerifier::trust_file(db, &path, BOT_LAYOUT_MIGRATION_ACTOR).await?;
    } else {
        report.pending_trust.push(path.clone());
        audit_pending(db, &path, None).await;
    }
    let mut stored = record.manifest.clone();
    for bot in &added {
        if !stored.has_bot(bot) {
            stored.bots.push(bot.clone());
        }
    }
    db.projects()
        .upsert_project(&ProjectRecord {
            manifest: if was_trusted { manifest } else { stored },
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
            ..record
        })
        .await?;
    for bot in added {
        tracing::info!(project_id = %project_id, bot_id = %bot, "attached Bot to Project");
        report.attached.push((project_id.clone(), bot));
    }
    Ok(())
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

async fn audit_pending(db: &StorageDb, path: &Path, sha256: Option<&str>) {
    let entry = NewAuditLog {
        timestamp_ms: chrono::Utc::now().timestamp_millis(),
        actor: BOT_LAYOUT_MIGRATION_ACTOR.to_owned(),
        action_kind: "config_trust.pending".to_owned(),
        target: path.to_string_lossy().into_owned(),
        decision: "pending".to_owned(),
        details: serde_json::json!({ "sha256": sha256, "reason": "moved to the global Bot layout" }),
    };
    if let Err(err) = db.audit().insert_audit_log(&entry).await {
        tracing::warn!(error = %err, "failed to write audit log");
    }
}
