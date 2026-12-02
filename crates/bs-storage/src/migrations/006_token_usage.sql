-- Token usage per agent turn (T3.6).
--
-- One row per (turn, harness, model): a turn that a steer or an access grant restarts can add
-- more than one row. Token counts follow `bs_proto::TokenUsage`: `input_tokens` excludes cache
-- reads and cache writes; `output_tokens` includes reasoning tokens.
--
-- No foreign key to `sessions`: usage is an accounting record and stays when a session row
-- goes away.

CREATE TABLE IF NOT EXISTS token_usage (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    bot_id TEXT,
    project_id TEXT,
    harness TEXT NOT NULL,
    model TEXT,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_token_usage_session
    ON token_usage (session_id, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_token_usage_bot
    ON token_usage (bot_id, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_token_usage_project
    ON token_usage (project_id, created_at_ms);
