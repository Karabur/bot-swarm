-- Managed external MCP servers (global, per-project, per-bot) and bot create/authorize requests.

CREATE TABLE mcp_servers (
    server_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    display_name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    scope TEXT NOT NULL,              -- 'global' | 'project' | 'bot'
    project_id TEXT,                  -- non-null when scope = 'project'
    bot_id TEXT,                      -- non-null when scope = 'bot'
    transport_kind TEXT NOT NULL,     -- 'stdio' | 'http'
    transport_config_json TEXT NOT NULL, -- non-secret config (url/headers or command/args/cwd/env/secret_env_keys)
    auth_kind TEXT NOT NULL DEFAULT 'none', -- 'none' | 'bearer_token' | 'api_key' | 'headers' | 'oauth2'
    auth_status TEXT NOT NULL DEFAULT 'not_required', -- 'not_required' | 'unauthorized' | 'pending' | 'authorized' | 'expired' | 'error'
    auth_config_json TEXT NOT NULL DEFAULT '{}', -- non-secret auth metadata (header_name, OAuth endpoints, client_id, scopes, expires_at_ms)
    enabled INTEGER NOT NULL DEFAULT 1,
    created_by TEXT NOT NULL DEFAULT 'user',
    last_connected_at_ms INTEGER,
    last_error TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE INDEX idx_mcp_servers_scope
    ON mcp_servers (scope, project_id, bot_id);
CREATE INDEX idx_mcp_servers_name
    ON mcp_servers (name);

CREATE TABLE mcp_server_requests (
    request_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,               -- 'create' | 'authorize'
    session_id TEXT NOT NULL,
    bot_id TEXT,
    project_id TEXT,
    server_id TEXT,                   -- target server_id (for authorize, or created server_id after approval)
    server_name TEXT NOT NULL,
    scope TEXT NOT NULL,              -- 'global' | 'project' | 'bot'
    payload_json TEXT NOT NULL,       -- proposed server config or authorize params (never raw secrets)
    reason TEXT NOT NULL,
    status TEXT NOT NULL,             -- 'pending' | 'approved' | 'denied' | 'expired'
    user_note TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER
);

CREATE INDEX idx_mcp_server_requests_status
    ON mcp_server_requests (status, created_at_ms);
CREATE INDEX idx_mcp_server_requests_session
    ON mcp_server_requests (session_id);
