-- Per-origin frontier queries for group chat sync (review-3 F2).
CREATE INDEX IF NOT EXISTS idx_group_messages_channel_origin_hlc
    ON group_messages (channel_id, origin_node_id, hlc);
