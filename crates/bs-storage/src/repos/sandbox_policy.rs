//! Repository for the user-managed sandbox deny list and sandbox settings (`SEC-U2`).
//!
//! The list is seeded once with [`default_user_deny_seed`] the first time it is read. Removed
//! seed entries are never re-added. Paths are stored as entered after
//! [`normalize_deny_path`]: absolute, or `~/`-relative (expanded against `$HOME` when a run's
//! sandbox is built, so the same database works for any home directory).

use crate::db::StorageDb;
use crate::error::{Result, StorageError};
use bs_proto::CliMode;
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// `sandbox_settings` key set once the default deny list has been seeded.
const KEY_DENY_LIST_SEEDED: &str = "deny_list_seeded";
/// `sandbox_settings` key holding the node-wide default [`CliMode`].
const KEY_CLI_MODE_DEFAULT: &str = "cli_mode_default";

/// Where a user deny-list entry came from.
pub const DENY_ORIGIN_SEED: &str = "seed";
/// Entry added by the user (Settings window or `bot-swarm-daemon sandbox deny`).
pub const DENY_ORIGIN_USER: &str = "user";

/// One persisted entry of the user-managed deny list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxDenyRecord {
    /// Normalized path (`/abs/path` or `~/rel/path`).
    pub path: String,
    /// Free-text reason shown in Settings.
    pub note: String,
    /// [`DENY_ORIGIN_SEED`] or [`DENY_ORIGIN_USER`].
    pub origin: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A shipped default deny-list entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultDenyEntry {
    pub path: &'static str,
    pub note: &'static str,
}

const fn entry(path: &'static str, note: &'static str) -> DefaultDenyEntry {
    DefaultDenyEntry { path, note }
}

/// Personal-data paths denied on every platform (in addition to the built-in core list:
/// `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/gh`, and Bot Swarm's own state).
const COMMON_DEFAULTS: &[DefaultDenyEntry] = &[
    entry("~/.azure", "Azure CLI credentials"),
    entry("~/.config/gcloud", "Google Cloud SDK credentials"),
    entry("~/.kube", "Kubernetes cluster credentials"),
    entry("~/.docker", "Docker registry credentials (config.json)"),
    entry("~/.netrc", "Saved HTTP/FTP passwords used by curl and git"),
    entry(
        "~/.git-credentials",
        "Git credential store (plaintext tokens)",
    ),
    entry("~/.npmrc", "npm registry auth tokens"),
    entry("~/.pypirc", "PyPI upload tokens"),
    entry("~/.cargo/credentials.toml", "crates.io API token"),
    entry("~/.gem/credentials", "RubyGems API key"),
    entry("~/.vault-token", "HashiCorp Vault token"),
    entry("~/.terraform.d", "Terraform Cloud credentials"),
    entry("~/.config/op", "1Password CLI configuration"),
    entry("~/.password-store", "pass password store"),
    entry(
        "~/.zsh_history",
        "Shell history (may contain pasted secrets)",
    ),
    entry(
        "~/.bash_history",
        "Shell history (may contain pasted secrets)",
    ),
];

#[cfg(target_os = "macos")]
const PLATFORM_DEFAULTS: &[DefaultDenyEntry] = &[
    entry("~/Library/Keychains", "macOS keychains"),
    entry("~/Library/Messages", "iMessage / SMS history"),
    entry("~/Library/Mail", "Apple Mail data"),
    entry("~/Library/Cookies", "Browser and app cookies"),
    entry("~/Library/Safari", "Safari history and data"),
    entry(
        "~/Library/Containers/com.apple.Safari",
        "Safari sandbox container",
    ),
    entry(
        "~/Library/Application Support/Google/Chrome",
        "Chrome profiles (cookies, saved passwords)",
    ),
    entry(
        "~/Library/Application Support/Firefox",
        "Firefox profiles (cookies, saved passwords)",
    ),
    entry(
        "~/Library/Application Support/BraveSoftware",
        "Brave profiles (cookies, saved passwords)",
    ),
    entry(
        "~/Library/Application Support/Arc",
        "Arc profiles (cookies, saved passwords)",
    ),
    entry(
        "~/Library/Application Support/Microsoft Edge",
        "Edge profiles (cookies, saved passwords)",
    ),
    entry(
        "~/Library/Application Support/1Password",
        "1Password app data",
    ),
    entry(
        "~/Library/Group Containers/2BUA8C4S2C.com.1password",
        "1Password shared container",
    ),
    entry(
        "~/Library/Application Support/MobileSync",
        "iPhone / iPad backups",
    ),
    entry(
        "~/Documents",
        "Personal files; also avoids macOS privacy prompts. Projects inside stay reachable",
    ),
    entry(
        "~/Desktop",
        "Personal files; also avoids macOS privacy prompts. Projects inside stay reachable",
    ),
    entry(
        "~/Downloads",
        "Personal files; also avoids macOS privacy prompts. Projects inside stay reachable",
    ),
];

#[cfg(not(target_os = "macos"))]
const PLATFORM_DEFAULTS: &[DefaultDenyEntry] = &[
    entry("~/.local/share/keyrings", "GNOME keyring"),
    entry("~/.mozilla", "Firefox profiles (cookies, saved passwords)"),
    entry(
        "~/.config/google-chrome",
        "Chrome profiles (cookies, saved passwords)",
    ),
    entry(
        "~/.config/chromium",
        "Chromium profiles (cookies, saved passwords)",
    ),
    entry(
        "~/.config/BraveSoftware",
        "Brave profiles (cookies, saved passwords)",
    ),
    entry("~/.thunderbird", "Thunderbird mail data"),
];

/// The default user deny list seeded on first use (common entries + this platform's entries).
pub fn default_user_deny_seed() -> Vec<DefaultDenyEntry> {
    COMMON_DEFAULTS
        .iter()
        .chain(PLATFORM_DEFAULTS)
        .copied()
        .collect()
}

/// Validates and normalizes a deny-list path.
///
/// Accepts an absolute path or a `~/`-relative path. Removes `.` segments, duplicate and
/// trailing slashes. Rejects `..` segments, `~user` forms, control characters, and paths that
/// would deny the whole file system or the whole home directory.
pub fn normalize_deny_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidArgument(
            "deny path cannot be empty".to_owned(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(StorageError::InvalidArgument(
            "deny path cannot contain control characters".to_owned(),
        ));
    }
    let (prefix, rest) = if trimmed == "~" {
        ("~", "")
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        ("~", rest)
    } else if trimmed.starts_with('~') {
        return Err(StorageError::InvalidArgument(format!(
            "`{trimmed}`: only `~/...` is supported, not `~user`"
        )));
    } else if let Some(rest) = trimmed.strip_prefix('/') {
        ("", rest)
    } else {
        return Err(StorageError::InvalidArgument(format!(
            "`{trimmed}` must be an absolute path or start with `~/`"
        )));
    };

    let mut segments = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                return Err(StorageError::InvalidArgument(format!(
                    "`{trimmed}` cannot contain `..`"
                )));
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        let what = if prefix == "~" {
            "the whole home directory"
        } else {
            "the whole file system"
        };
        return Err(StorageError::InvalidArgument(format!(
            "`{trimmed}` would deny {what}; bots could not run"
        )));
    }
    Ok(format!("{prefix}/{}", segments.join("/")))
}

/// Result of [`SandboxPolicyRepo::upsert_deny`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenyUpsert {
    /// The stored entry after the write.
    pub record: SandboxDenyRecord,
    /// `true` when the path was not on the list before.
    pub created: bool,
}

/// Async repository for `sandbox_deny_paths` and `sandbox_settings`.
#[derive(Debug, Clone)]
pub struct SandboxPolicyRepo {
    db: StorageDb,
}

impl SandboxPolicyRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Returns the user deny list (seeding the defaults on first use), sorted by path.
    pub async fn list_denies(&self) -> Result<Vec<SandboxDenyRecord>> {
        self.db.ensure_migrated().await?;
        self.db
            .write(|conn| {
                let tx = conn.transaction()?;
                seed_defaults_once(&tx)?;
                let records = {
                    let mut stmt = tx.prepare(
                        "SELECT path, note, origin, created_at_ms, updated_at_ms
                         FROM sandbox_deny_paths ORDER BY path",
                    )?;
                    let rows = stmt.query_map([], record_from_row)?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                tx.commit()?;
                Ok(records)
            })
            .await
    }

    /// Adds `path` to the deny list, or updates its note if it is already listed.
    pub async fn upsert_deny(&self, path: &str, note: &str) -> Result<DenyUpsert> {
        let path = normalize_deny_path(path)?;
        let note = note.trim().to_owned();
        if note.chars().any(|c| c.is_control() && c != '\t') {
            return Err(StorageError::InvalidArgument(
                "note cannot contain control characters".to_owned(),
            ));
        }
        self.db.ensure_migrated().await?;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                seed_defaults_once(&tx)?;
                let now = Utc::now().timestamp_millis();
                let existed: bool = tx
                    .query_row(
                        "SELECT 1 FROM sandbox_deny_paths WHERE path = ?1",
                        params![path],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if existed {
                    tx.execute(
                        "UPDATE sandbox_deny_paths SET note = ?2, updated_at_ms = ?3 WHERE path = ?1",
                        params![path, note, now],
                    )?;
                } else {
                    tx.execute(
                        "INSERT INTO sandbox_deny_paths (path, note, origin, created_at_ms, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?4)",
                        params![path, note, DENY_ORIGIN_USER, now],
                    )?;
                }
                let record = tx.query_row(
                    "SELECT path, note, origin, created_at_ms, updated_at_ms
                     FROM sandbox_deny_paths WHERE path = ?1",
                    params![path],
                    record_from_row,
                )?;
                tx.commit()?;
                Ok(DenyUpsert {
                    record,
                    created: !existed,
                })
            })
            .await
    }

    /// Removes `path` from the deny list. Returns the removed entry, or `None` if not listed.
    pub async fn remove_deny(&self, path: &str) -> Result<Option<SandboxDenyRecord>> {
        let path = normalize_deny_path(path)?;
        self.db.ensure_migrated().await?;
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                seed_defaults_once(&tx)?;
                let existing = tx
                    .query_row(
                        "SELECT path, note, origin, created_at_ms, updated_at_ms
                         FROM sandbox_deny_paths WHERE path = ?1",
                        params![path],
                        record_from_row,
                    )
                    .optional()?;
                if existing.is_some() {
                    tx.execute(
                        "DELETE FROM sandbox_deny_paths WHERE path = ?1",
                        params![path],
                    )?;
                }
                tx.commit()?;
                Ok(existing)
            })
            .await
    }

    /// The node-wide default [`CliMode`] (full access unless changed in Settings).
    pub async fn cli_mode_default(&self) -> Result<CliMode> {
        self.db.ensure_migrated().await?;
        let raw: Option<String> = self
            .db
            .read(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM sandbox_settings WHERE key = ?1",
                        params![KEY_CLI_MODE_DEFAULT],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
            .await?;
        match raw {
            None => Ok(CliMode::default()),
            Some(value) => CliMode::parse(&value).ok_or(StorageError::InvalidPersistedValue {
                field: "cli_mode_default",
                value,
            }),
        }
    }

    /// Sets the node-wide default [`CliMode`] and returns the previous value.
    pub async fn set_cli_mode_default(&self, mode: CliMode) -> Result<CliMode> {
        let previous = self.cli_mode_default().await?;
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO sandbox_settings (key, value, updated_at_ms) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                                                    updated_at_ms = excluded.updated_at_ms",
                    params![
                        KEY_CLI_MODE_DEFAULT,
                        mode.as_str(),
                        Utc::now().timestamp_millis()
                    ],
                )?;
                Ok(())
            })
            .await?;
        Ok(previous)
    }

    /// Reads one free-form `sandbox_settings` value (for example the security-layer settings
    /// as JSON). `None` when the key was never written.
    pub async fn setting(&self, key: &str) -> Result<Option<String>> {
        self.db.ensure_migrated().await?;
        let key = key.to_owned();
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT value FROM sandbox_settings WHERE key = ?1",
                        params![key],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
            .await
    }

    /// Writes one free-form `sandbox_settings` value and returns the previous one.
    pub async fn set_setting(&self, key: &str, value: &str) -> Result<Option<String>> {
        let previous = self.setting(key).await?;
        let key = key.to_owned();
        let value = value.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO sandbox_settings (key, value, updated_at_ms) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value,
                                                    updated_at_ms = excluded.updated_at_ms",
                    params![key, value, Utc::now().timestamp_millis()],
                )?;
                Ok(())
            })
            .await?;
        Ok(previous)
    }
}

fn record_from_row(row: &Row<'_>) -> rusqlite::Result<SandboxDenyRecord> {
    Ok(SandboxDenyRecord {
        path: row.get(0)?,
        note: row.get(1)?,
        origin: row.get(2)?,
        created_at_ms: row.get(3)?,
        updated_at_ms: row.get(4)?,
    })
}

/// Inserts [`default_user_deny_seed`] once per database (tracked in `sandbox_settings`).
fn seed_defaults_once(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let seeded = tx
        .query_row(
            "SELECT 1 FROM sandbox_settings WHERE key = ?1",
            params![KEY_DENY_LIST_SEEDED],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if seeded {
        return Ok(());
    }
    let now = Utc::now().timestamp_millis();
    for item in default_user_deny_seed() {
        tx.execute(
            "INSERT OR IGNORE INTO sandbox_deny_paths (path, note, origin, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![item.path, item.note, DENY_ORIGIN_SEED, now],
        )?;
    }
    tx.execute(
        "INSERT INTO sandbox_settings (key, value, updated_at_ms) VALUES (?1, '1', ?2)",
        params![KEY_DENY_LIST_SEEDED, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn normalize_deny_path_accepts_home_and_absolute_and_rejects_unsafe_forms() -> Result<()> {
        assert_eq!(normalize_deny_path(" ~/.kube/ ")?, "~/.kube");
        assert_eq!(normalize_deny_path("/opt//secrets/./x/")?, "/opt/secrets/x");
        for bad in [
            "",
            "relative/path",
            "~other/.ssh",
            "~",
            "~/",
            "/",
            "/a/../b",
            "/a\nb",
        ] {
            assert!(
                normalize_deny_path(bad).is_err(),
                "`{bad}` must be rejected"
            );
        }
        for seed in default_user_deny_seed() {
            assert_eq!(
                normalize_deny_path(seed.path)?,
                seed.path,
                "seed not normalized"
            );
            assert!(!seed.note.is_empty());
        }
        Ok(())
    }

    #[tokio::test]
    async fn deny_list_seeds_once_and_supports_add_note_remove() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = SandboxPolicyRepo::new(db.clone());

        let seeded = repo.list_denies().await?;
        assert_eq!(seeded.len(), default_user_deny_seed().len());
        assert!(seeded.iter().all(|r| r.origin == DENY_ORIGIN_SEED));
        assert!(seeded.iter().any(|r| r.path == "~/.kube"));

        // Removing a seed entry is permanent: listing again does not re-seed it.
        let removed = repo.remove_deny("~/.kube/").await?;
        assert_eq!(removed.map(|r| r.path), Some("~/.kube".to_owned()));
        assert!(repo.remove_deny("~/.kube").await?.is_none());
        assert!(!repo
            .list_denies()
            .await?
            .iter()
            .any(|r| r.path == "~/.kube"));

        let added = repo.upsert_deny("~/clients//acme", "client NDA").await?;
        assert!(added.created);
        assert_eq!(added.record.path, "~/clients/acme");
        assert_eq!(added.record.origin, DENY_ORIGIN_USER);
        let edited = repo.upsert_deny("~/clients/acme", "updated note").await?;
        assert!(!edited.created);
        assert_eq!(edited.record.note, "updated note");
        assert!(repo.upsert_deny("/", "everything").await.is_err());

        let list = repo.list_denies().await?;
        assert_eq!(list.len(), default_user_deny_seed().len());
        Ok(())
    }

    #[tokio::test]
    async fn cli_mode_defaults_to_full_access_and_persists() -> Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let repo = SandboxPolicyRepo::new(db);
        assert_eq!(repo.cli_mode_default().await?, CliMode::FullAccess);
        let previous = repo.set_cli_mode_default(CliMode::CliDefault).await?;
        assert_eq!(previous, CliMode::FullAccess);
        assert_eq!(repo.cli_mode_default().await?, CliMode::CliDefault);
        Ok(())
    }
}
