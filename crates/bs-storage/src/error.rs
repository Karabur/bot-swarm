//! Error and result types for `bs-storage`.

use thiserror::Error;

/// Unified error type returned by storage, workspace, memory, and config-trust operations.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Underlying SQLite error.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// Filesystem or OS IO error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    /// TOML deserialization error.
    #[error("toml parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    /// TOML serialization error.
    #[error("toml serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    /// Filesystem watcher (`notify`) error.
    #[error("file watcher error: {0}")]
    Notify(#[from] notify::Error),

    /// Canonical identifier parse error.
    #[error("identifier parse error: {0}")]
    IdParse(#[from] bs_proto::IdParseError),

    /// HLC timestamp parse error.
    #[error("hlc parse error: {0}")]
    HlcParse(#[from] bs_proto::HlcParseError),

    /// Blocking background task failed to join.
    #[error("background task join error: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),

    /// The dedicated SQLite writer worker thread has shut down.
    #[error("storage database worker thread is closed")]
    WorkerClosed,

    /// A write job panicked on the writer thread. The job's work was rolled back
    /// and the writer thread keeps serving later jobs.
    #[error("storage write job panicked: {0}")]
    WriteJobPanicked(String),

    /// `state.db` was migrated by a newer Bot Swarm build. This build refuses to write
    /// against a schema it does not know.
    #[error(
        "state.db has schema version {db_version}, but this build supports up to \
         {supported_version}; upgrade Bot Swarm or restore an older backup"
    )]
    SchemaTooNew {
        db_version: i64,
        supported_version: i64,
    },

    /// An applied migration script no longer matches the checksum recorded when it ran.
    #[error(
        "migration {version} was edited after it was applied (recorded checksum {recorded}, \
         embedded {expected}); shipped migrations are immutable, add a new migration instead"
    )]
    MigrationChecksumMismatch {
        version: i64,
        recorded: String,
        expected: String,
    },

    /// `state.db` failed its integrity check. Bot Swarm refuses to run on it.
    #[error(
        "{} failed its integrity check ({details}); Bot Swarm will not run on a damaged \
         database. Stop Bot Swarm and run `bot-swarm-daemon restore <snapshot>` with a file \
         from the backups folder next to it",
        path.display()
    )]
    Corrupt {
        path: std::path::PathBuf,
        details: String,
    },

    /// Another process already owns this Bot Swarm home (see [`crate::HomeLock`]).
    #[error(
        "another Bot Swarm process ({holder}) already owns {}; stop it first, or use a \
         different home (--home or BOT_SWARM_HOME)",
        home.display()
    )]
    HomeLocked {
        home: std::path::PathBuf,
        holder: String,
    },

    /// The live schema does not match what the migrations define.
    #[error("schema mismatch: {0}")]
    SchemaMismatch(String),

    /// Invalid state or enum string encountered in persisted storage.
    #[error("invalid persisted value for {field}: `{value}`")]
    InvalidPersistedValue { field: &'static str, value: String },

    /// A write would go over a storage quota (for example a plugin's `plugin_kv` limits).
    #[error("quota exceeded: {0}")]
    QuotaExceeded(String),

    /// Caller provided an invalid path segment, slug, or argument.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Failed to resolve the user home directory.
    #[error("could not resolve user home directory")]
    MissingHomeDir,
}

/// Convenience result alias for `bs-storage`.
pub type Result<T> = std::result::Result<T, StorageError>;
