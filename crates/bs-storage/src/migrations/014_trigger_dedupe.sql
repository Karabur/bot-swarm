-- Trigger cooldowns and webhook delivery dedupe survive a restart (review-3 R16).
-- One row per trigger with a cooldown: when it last fired.
CREATE TABLE trigger_cooldowns (
    trigger_key TEXT PRIMARY KEY,
    last_fired_ms INTEGER NOT NULL
);

-- One row per (trigger, delivery id) that was dispatched or is being dispatched. Rows older
-- than the dedupe TTL are pruned.
CREATE TABLE trigger_deliveries (
    delivery_key TEXT PRIMARY KEY,
    received_ms INTEGER NOT NULL
);

CREATE INDEX idx_trigger_deliveries_received ON trigger_deliveries (received_ms);
