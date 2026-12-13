//! `direnv`-style SHA-256 config hash-pinning and debounced filesystem watcher (`SEC-S2`, `T1.5`).

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use crate::repos::NewAuditLog;
use chrono::Utc;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::{debug, warn};

/// Default debounce window for config file change notifications (`250ms`).
pub const DEFAULT_DEBOUNCE_DURATION: Duration = Duration::from_millis(250);

/// Trust evaluation result for a configuration file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustStatus {
    /// File hash matches the record in `trusted_config_hashes`.
    Trusted { sha256: String },
    /// File has never been approved in `trusted_config_hashes`.
    UntrustedNew { sha256: String },
    /// File hash changed outside Bot Swarm's trusted save/approval path.
    UntrustedModified {
        prev_sha256: String,
        new_sha256: String,
    },
}

impl TrustStatus {
    /// Returns `true` only when the file is currently trusted.
    pub fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted { .. })
    }
}

/// Persisted row in `trusted_config_hashes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedConfigHashRecord {
    pub config_path: String,
    pub sha256_hex: String,
    pub approved_at_ms: i64,
    pub approved_by: String,
}

/// Verifies and pins canonical SHA-256 hashes of `bot.toml` and `project.toml` files (`SEC-S2`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ConfigTrustVerifier;

impl ConfigTrustVerifier {
    /// Normalizes CRLF (`\r\n`) line endings to LF (`\n`).
    pub fn canonicalize_bytes(raw: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'\r' && raw.get(i + 1) == Some(&b'\n') {
                out.push(b'\n');
                i += 2;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        out
    }

    /// Computes lowercase hex SHA-256 over CRLF-normalized bytes.
    pub fn sha256_canonical_hex(raw: &[u8]) -> String {
        let canonical = Self::canonicalize_bytes(raw);
        let digest = Sha256::digest(&canonical);
        hex::encode(digest)
    }

    /// Reads `path`, computes its canonical SHA-256, and compares it with `trusted_config_hashes`.
    pub async fn verify_file(db: &StorageDb, path: &Path) -> Result<TrustStatus> {
        let (canonical_path, computed_sha256) = hash_file_on_disk(path).await?;
        let key = path_to_key(&canonical_path)?;

        let stored: Option<String> = db
            .read(move |conn| {
                let row = conn
                    .query_row(
                        "SELECT sha256_hex FROM trusted_config_hashes WHERE config_path = ?1",
                        params![key],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                Ok(row)
            })
            .await?;

        match stored {
            None => Ok(TrustStatus::UntrustedNew {
                sha256: computed_sha256,
            }),
            Some(prev_sha256) if prev_sha256 == computed_sha256 => Ok(TrustStatus::Trusted {
                sha256: computed_sha256,
            }),
            Some(prev_sha256) => Ok(TrustStatus::UntrustedModified {
                prev_sha256,
                new_sha256: computed_sha256,
            }),
        }
    }

    /// Pins `path`'s current canonical SHA-256 in `trusted_config_hashes` and writes an `audit_logs` record.
    pub async fn trust_file(db: &StorageDb, path: &Path, approved_by: &str) -> Result<String> {
        let (canonical_path, sha256) = hash_file_on_disk(path).await?;
        pin_hash(db, &canonical_path, &sha256, approved_by).await?;
        Ok(sha256)
    }

    /// Pins an explicit, already-reviewed canonical SHA-256 for `path` without re-reading the file.
    ///
    /// Used by the Core approval UI: the user approves the exact bytes they were shown, so if
    /// the file changes concurrently the new content stays untrusted (`SEC-S2`).
    pub async fn trust_reviewed_hash(
        db: &StorageDb,
        path: &Path,
        sha256: &str,
        approved_by: &str,
    ) -> Result<()> {
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(StorageError::InvalidArgument(format!(
                "invalid sha256 hex digest `{sha256}`"
            )));
        }
        let canonical_path = canonicalize_existing_or_lexical(path).await?;
        pin_hash(
            db,
            &canonical_path,
            &sha256.to_ascii_lowercase(),
            approved_by,
        )
        .await
    }

    /// Removes a trusted hash record for `path` and logs the revocation to `audit_logs`.
    pub async fn revoke_trust(db: &StorageDb, path: &Path, actor: &str) -> Result<bool> {
        let canonical = canonicalize_existing_or_lexical(path).await?;
        let key = path_to_key(&canonical)?;
        let actor_owned = actor.to_owned();
        let now_ms = Utc::now().timestamp_millis();

        let removed = db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let changed = tx.execute(
                    "DELETE FROM trusted_config_hashes WHERE config_path = ?1",
                    params![&key],
                )?;
                if changed > 0 {
                    tx.execute(
                        "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            now_ms,
                            actor_owned,
                            "config_trust_revoked",
                            key,
                            "allow",
                            "{}"
                        ],
                    )?;
                }
                tx.commit()?;
                Ok(changed > 0)
            })
            .await?;

        Ok(removed)
    }

    /// Retrieves the stored trust record for `path`, if any.
    pub async fn get_trusted_hash(
        db: &StorageDb,
        path: &Path,
    ) -> Result<Option<TrustedConfigHashRecord>> {
        let canonical = canonicalize_existing_or_lexical(path).await?;
        let key = path_to_key(&canonical)?;
        db.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT config_path, sha256_hex, approved_at_ms, approved_by
                     FROM trusted_config_hashes
                     WHERE config_path = ?1",
                    params![key],
                    |r| {
                        Ok(TrustedConfigHashRecord {
                            config_path: r.get(0)?,
                            sha256_hex: r.get(1)?,
                            approved_at_ms: r.get(2)?,
                            approved_by: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// Convenience helper to record a trust-related audit event directly.
    pub async fn log_audit(db: &StorageDb, entry: &NewAuditLog) -> Result<i64> {
        db.audit().insert_audit_log(entry).await
    }
}

/// Config or prompt file categories monitored by [`ConfigWatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigFileKind {
    BotToml,
    ProjectToml,
    /// `project.settings.toml`: not pinned; a change applies at once.
    ProjectSettingsToml,
    SoulMd,
    AgentsMd,
}

impl ConfigFileKind {
    /// Classifies a path by its file name if it is a watched Bot Swarm config/context file.
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        match name {
            "bot.toml" => Some(Self::BotToml),
            "project.toml" => Some(Self::ProjectToml),
            "project.settings.toml" => Some(Self::ProjectSettingsToml),
            "SOUL.md" => Some(Self::SoulMd),
            "AGENTS.md" => Some(Self::AgentsMd),
            _ => None,
        }
    }
}

/// Debounced notification emitted when a watched configuration or persona file changes on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChangedEvent {
    pub path: PathBuf,
    pub kind: ConfigFileKind,
    pub observed_at_ms: i64,
}

/// Debounced `notify` directory watcher emitting [`ConfigChangedEvent`]s for
/// `bot.toml`, `project.toml`, `project.settings.toml`, `SOUL.md`, and `AGENTS.md`.
pub struct ConfigWatcher {
    watcher: RecommendedWatcher,
}

impl ConfigWatcher {
    /// Spawns a debounced watcher with the default `250ms` debounce window.
    pub fn spawn_default() -> Result<(Self, mpsc::UnboundedReceiver<ConfigChangedEvent>)> {
        Self::spawn(DEFAULT_DEBOUNCE_DURATION)
    }

    /// Spawns a debounced watcher with a custom debounce duration.
    pub fn spawn(
        debounce: Duration,
    ) -> Result<(Self, mpsc::UnboundedReceiver<ConfigChangedEvent>)> {
        let (raw_tx, raw_rx) = mpsc::unbounded_channel::<(PathBuf, ConfigFileKind)>();
        let (out_tx, out_rx) = mpsc::unbounded_channel::<ConfigChangedEvent>();

        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| match res {
            Ok(event) => {
                if !is_relevant_event_kind(&event.kind) {
                    return;
                }
                for path in event.paths {
                    if let Some(kind) = ConfigFileKind::from_path(&path) {
                        let _ = raw_tx.send((path, kind));
                    }
                }
            }
            Err(err) => {
                warn!(error = %err, "config file watcher received notify error");
            }
        })?;

        tokio::spawn(debounce_loop(debounce, raw_rx, out_tx));
        Ok((Self { watcher }, out_rx))
    }

    /// Registers a directory (recursively) with the underlying file watcher.
    pub fn watch_dir(&mut self, dir: &Path) -> Result<()> {
        debug!(path = %dir.display(), "watching directory for config changes");
        self.watcher.watch(dir, RecursiveMode::Recursive)?;
        Ok(())
    }

    /// Registers only the files directly inside `dir` (not its subdirectories).
    ///
    /// Use it for a Bot workspace or a project `.bot-swarm/` directory: the pinned files sit at
    /// the top level, and a recursive watch would also follow task worktrees and memory files.
    pub fn watch_dir_non_recursive(&mut self, dir: &Path) -> Result<()> {
        debug!(path = %dir.display(), "watching directory (non-recursive) for config changes");
        self.watcher.watch(dir, RecursiveMode::NonRecursive)?;
        Ok(())
    }

    /// Stops watching a previously registered directory.
    pub fn unwatch_dir(&mut self, dir: &Path) -> Result<()> {
        self.watcher.unwatch(dir)?;
        Ok(())
    }
}

fn is_relevant_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

async fn debounce_loop(
    debounce: Duration,
    mut raw_rx: mpsc::UnboundedReceiver<(PathBuf, ConfigFileKind)>,
    out_tx: mpsc::UnboundedSender<ConfigChangedEvent>,
) {
    let mut pending: HashMap<PathBuf, (ConfigFileKind, Instant)> = HashMap::new();

    loop {
        let next_deadline = pending.values().map(|&(_, deadline)| deadline).min();

        match next_deadline {
            None => match raw_rx.recv().await {
                Some((path, kind)) => {
                    pending.insert(path, (kind, Instant::now() + debounce));
                }
                None => break,
            },
            Some(deadline) => {
                tokio::select! {
                    maybe_item = raw_rx.recv() => {
                        match maybe_item {
                            Some((path, kind)) => {
                                pending.insert(path, (kind, Instant::now() + debounce));
                            }
                            None => {
                                // Channel closed; flush remaining pending events and exit.
                                for (path, (kind, _)) in pending.drain() {
                                    let _ = out_tx.send(ConfigChangedEvent {
                                        path,
                                        kind,
                                        observed_at_ms: Utc::now().timestamp_millis(),
                                    });
                                }
                                break;
                            }
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        let now = Instant::now();
                        let ready: Vec<PathBuf> = pending
                            .iter()
                            .filter_map(|(path, &(_, due))| if due <= now { Some(path.clone()) } else { None })
                            .collect();

                        for path in ready {
                            if let Some((kind, _)) = pending.remove(&path) {
                                let evt = ConfigChangedEvent {
                                    path,
                                    kind,
                                    observed_at_ms: Utc::now().timestamp_millis(),
                                };
                                if out_tx.send(evt).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn pin_hash(
    db: &StorageDb,
    canonical_path: &Path,
    sha256: &str,
    approved_by: &str,
) -> Result<()> {
    let key = path_to_key(canonical_path)?;
    let actor = approved_by.to_owned();
    let sha_for_db = sha256.to_owned();
    let now_ms = Utc::now().timestamp_millis();

    db.write(move |conn| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO trusted_config_hashes (config_path, sha256_hex, approved_at_ms, approved_by)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(config_path) DO UPDATE SET
                sha256_hex = excluded.sha256_hex,
                approved_at_ms = excluded.approved_at_ms,
                approved_by = excluded.approved_by",
            params![&key, &sha_for_db, now_ms, &actor],
        )?;

        let details_json = serde_json::json!({
            "sha256": sha_for_db,
        })
        .to_string();

        tx.execute(
            "INSERT INTO audit_logs (timestamp_ms, actor, action_kind, target, decision, details_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![now_ms, actor, "config_trust", key, "allow", details_json],
        )?;

        tx.commit()?;
        Ok(())
    })
    .await
}

async fn hash_file_on_disk(path: &Path) -> Result<(PathBuf, String)> {
    let path_owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<(PathBuf, String)> {
        let canonical = std::fs::canonicalize(&path_owned)?;
        let bytes = std::fs::read(&canonical)?;
        let sha256 = ConfigTrustVerifier::sha256_canonical_hex(&bytes);
        Ok((canonical, sha256))
    })
    .await?
}

async fn canonicalize_existing_or_lexical(path: &Path) -> Result<PathBuf> {
    let path_owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        match std::fs::canonicalize(&path_owned) {
            Ok(p) => Ok(p),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(path_owned),
            Err(err) => Err(err.into()),
        }
    })
    .await?
}

fn path_to_key(path: &Path) -> Result<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| StorageError::InvalidArgument("config path is not valid UTF-8".to_owned()))
}
