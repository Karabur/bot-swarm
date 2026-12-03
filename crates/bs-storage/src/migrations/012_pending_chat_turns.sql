-- Chat turns that wait in a session's FIFO, kept across restarts (review-3 R5).
-- `origin` says who queued the turn (`user`, `group_wake`, `task_callback`); `origin_json`
-- holds what the owner needs to finish it (for a group wake: the channel and trigger message).
-- `started_at_ms` is set when the turn starts; a started turn is not replayed.
CREATE TABLE IF NOT EXISTS pending_chat_turns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(session_id) ON DELETE CASCADE,
    input_prompt TEXT NOT NULL,
    origin TEXT NOT NULL,
    origin_json TEXT,
    started_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_pending_chat_turns_session
    ON pending_chat_turns (session_id, id);
