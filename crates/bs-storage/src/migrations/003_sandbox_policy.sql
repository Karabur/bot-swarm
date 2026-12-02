-- User-managed sandbox deny list and sandbox settings (SEC-U2, SEC-S2).
--
-- The deny list lives in state.db (not in a config file) because state.db is
-- already on the core deny list: no sandboxed agent can read or edit it, and
-- every change goes through Core code that writes an audit_logs row.
-- Built-in "core" denials (~/.ssh, ~/.bot-swarm internals, sibling Bot
-- workspaces, ...) are compiled in and never stored here.

CREATE TABLE IF NOT EXISTS sandbox_deny_paths (
    -- Absolute path or `~/`-relative path (expanded against $HOME at run time).
    path TEXT PRIMARY KEY,
    note TEXT NOT NULL DEFAULT '',
    -- 'seed' (shipped default list) or 'user' (added in Settings / CLI).
    origin TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sandbox_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
