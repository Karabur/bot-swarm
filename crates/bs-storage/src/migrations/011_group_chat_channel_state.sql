-- Group chat anti-loop state per channel, kept across restarts (review-3 R12).
CREATE TABLE IF NOT EXISTS group_chat_channel_state (
    channel_id TEXT PRIMARY KEY,
    consecutive_bot_turns INTEGER NOT NULL,
    paused INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
