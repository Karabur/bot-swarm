-- Synced group messages that sync could not store yet (review-3 F6), for example a message
-- whose HLC is too far ahead of the local wall clock. `message_json` is the wire message.
-- `authentic = 1` means the origin node really wrote it, so its HLC counts in the sync frontier.
CREATE TABLE IF NOT EXISTS group_message_holds (
    msg_id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL,
    origin_node_id TEXT NOT NULL,
    hlc TEXT NOT NULL,
    reason TEXT NOT NULL,
    authentic INTEGER NOT NULL DEFAULT 1,
    from_peer_id TEXT NOT NULL,
    detail TEXT NOT NULL,
    message_json TEXT NOT NULL,
    held_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_group_message_holds_channel_origin_hlc
    ON group_message_holds (channel_id, origin_node_id, hlc);
