-- Access requests and grants of the security layer (T10.5).
--
-- A Bot (or a broker acting for it) asks for more access: a folder, a network host, an SSH
-- host, or something only a sandbox extension understands. The user answers in a trusted
-- window or with `bot-swarm-daemon access`. Both live in state.db, which no sandboxed agent
-- can read or write, so a Bot cannot approve its own request or add a grant.

CREATE TABLE IF NOT EXISTS access_requests (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    bot_id TEXT,
    project_id TEXT,
    -- Who raised it: 'bot' (the MCP tool), 'egress_proxy', 'ssh_agent', 'docker_filter'.
    source TEXT NOT NULL,
    -- The request as JSON (`bs_security::AccessRequest`).
    request_json TEXT NOT NULL,
    -- Canonical key of what is asked for (`bs_security::grant_key`).
    what_key TEXT NOT NULL,
    -- One plain sentence for the user, written by Core.
    summary TEXT NOT NULL,
    -- The Bot's own reason. Untrusted text.
    reason TEXT NOT NULL DEFAULT '',
    -- 'pending', 'approved', 'denied', 'expired'.
    status TEXT NOT NULL,
    -- For 'approved': 'once', 'session', 'bot', 'project' or 'global'.
    grant_scope TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER,
    resolved_by TEXT
);

CREATE INDEX IF NOT EXISTS idx_access_requests_status
    ON access_requests (status, created_at_ms);

CREATE TABLE IF NOT EXISTS access_grants (
    id TEXT PRIMARY KEY,
    -- 'session', 'bot', 'project' or 'global'.
    scope_kind TEXT NOT NULL,
    -- Session, Bot or project id. Empty for 'global'.
    scope_id TEXT NOT NULL DEFAULT '',
    -- The granted access as JSON (`bs_security::AccessRequest`).
    what_json TEXT NOT NULL,
    what_key TEXT NOT NULL,
    summary TEXT NOT NULL,
    -- The request that led to this grant, if any.
    request_id TEXT,
    created_at_ms INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    UNIQUE (scope_kind, scope_id, what_key)
);
