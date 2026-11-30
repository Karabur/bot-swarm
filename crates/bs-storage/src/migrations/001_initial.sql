-- Initial Bot Swarm SQLite schema (T1.3)

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS projects (
    project_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    anchor_path TEXT NOT NULL,
    repo_path TEXT,
    manifest_json TEXT NOT NULL,
    trust_status TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS bots (
    scope_project_id TEXT NOT NULL DEFAULT '',
    bot_id TEXT NOT NULL,
    workspace_path TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    trust_status TEXT NOT NULL,
    paused INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (scope_project_id, bot_id)
);

CREATE TABLE IF NOT EXISTS trusted_config_hashes (
    config_path TEXT PRIMARY KEY,
    sha256_hex TEXT NOT NULL,
    approved_at_ms INTEGER NOT NULL,
    approved_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    session_id TEXT PRIMARY KEY,
    project_id TEXT,
    bot_id TEXT,
    kind TEXT NOT NULL,
    channel_key TEXT,
    origin_session_id TEXT,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    worktree_path TEXT,
    worktree_branch TEXT,
    trigger_provenance_json TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_sessions_project_id
    ON sessions (project_id);

CREATE INDEX IF NOT EXISTS idx_sessions_bot_id
    ON sessions (bot_id);

CREATE TABLE IF NOT EXISTS session_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    role TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    UNIQUE(session_id, seq)
);

CREATE TABLE IF NOT EXISTS group_messages (
    msg_id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL,
    project_id TEXT,
    hlc TEXT NOT NULL,
    origin_node_id TEXT NOT NULL,
    sender_kind TEXT NOT NULL,
    sender_id TEXT NOT NULL,
    body TEXT NOT NULL,
    mentions_json TEXT NOT NULL,
    reply_to_msg_id TEXT,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_group_messages_channel_hlc
    ON group_messages (channel_id, hlc);

CREATE TABLE IF NOT EXISTS peer_sync_cursors (
    peer_node_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    last_hlc TEXT NOT NULL,
    PRIMARY KEY (peer_node_id, channel_id)
);

CREATE TABLE IF NOT EXISTS timer_cursors (
    trigger_key TEXT PRIMARY KEY,
    last_fired_ms INTEGER NOT NULL,
    next_fire_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS workflow_runs (
    run_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    status TEXT NOT NULL,
    current_step_id TEXT,
    state_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_workflow_runs_session_id
    ON workflow_runs (session_id);

CREATE TABLE IF NOT EXISTS workflow_steps (
    run_id TEXT NOT NULL REFERENCES workflow_runs(run_id) ON DELETE CASCADE,
    step_id TEXT NOT NULL,
    iteration INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    output_json TEXT,
    started_at_ms INTEGER,
    finished_at_ms INTEGER,
    PRIMARY KEY (run_id, step_id, iteration)
);

CREATE TABLE IF NOT EXISTS plugin_kv (
    plugin_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value_json TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (plugin_id, key)
);

CREATE TABLE IF NOT EXISTS package_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    package_id TEXT NOT NULL,
    archive_blob BLOB NOT NULL,
    plugin_kv_json TEXT NOT NULL,
    base_upstream_rev TEXT,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_package_snapshots_pkg_created
    ON package_snapshots (package_id, created_at_ms DESC);

CREATE TABLE IF NOT EXISTS change_requests (
    req_id TEXT PRIMARY KEY,
    session_id TEXT,
    bot_id TEXT,
    target_package_id TEXT NOT NULL,
    rationale TEXT NOT NULL,
    diff_text TEXT NOT NULL,
    permission_delta_json TEXT NOT NULL,
    status TEXT NOT NULL,
    reviewer_note TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER
);

CREATE TABLE IF NOT EXISTS audit_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp_ms INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action_kind TEXT NOT NULL,
    target TEXT NOT NULL,
    decision TEXT NOT NULL,
    details_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_logs_timestamp
    ON audit_logs (timestamp_ms DESC);
