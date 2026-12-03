-- Persisted Hybrid Logical Clock state, one row per local node (review-3 F4).
CREATE TABLE IF NOT EXISTS node_clock (
    node_id TEXT PRIMARY KEY,
    last_hlc TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
