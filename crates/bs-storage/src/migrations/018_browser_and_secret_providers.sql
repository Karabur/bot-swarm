-- Plan 13: OS-sandboxed browser profiles, settings, extendable secret providers, and takeover requests.

CREATE TABLE browser_settings (
    scope_key TEXT PRIMARY KEY, -- 'node' | 'bot:<bot_id>' | 'project:<project_id>'
    enabled INTEGER,            -- NULL = inherit
    profile_scope TEXT,         -- 'bot' | 'project' | 'bot_project' | 'ephemeral' | NULL = inherit
    network_policy TEXT,        -- 'open_public' | 'proxy_allowlist' | NULL = inherit
    secret_scopes_json TEXT,    -- JSON array or NULL = inherit
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE browser_profiles (
    profile_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,        -- 'bot' | 'project' | 'bot_project' | 'ephemeral'
    bot_id TEXT,
    project_id TEXT,
    created_at_ms INTEGER NOT NULL,
    last_used_at_ms INTEGER NOT NULL
);

CREATE INDEX idx_browser_profiles_bot ON browser_profiles (bot_id);
CREATE INDEX idx_browser_profiles_project ON browser_profiles (project_id);

CREATE TABLE browser_secret_providers (
    provider_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,         -- 'builtin' | '1password' | future provider kinds
    display_name TEXT NOT NULL,
    config_json TEXT NOT NULL,  -- non-secret config (e.g. 1Password vault_name)
    enabled INTEGER NOT NULL DEFAULT 1,
    read_only INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE browser_secret_policies (
    secret_id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    external_item_id TEXT NOT NULL,
    kind TEXT NOT NULL,         -- 'login' | 'session_bundle' | 'web_token'
    label TEXT NOT NULL,
    allowed_origins_json TEXT NOT NULL,
    username_hint TEXT,
    has_totp INTEGER NOT NULL DEFAULT 0,
    scope TEXT NOT NULL,        -- 'global' | 'project' | 'bot'
    bot_id TEXT,
    project_id TEXT,
    bot_access TEXT NOT NULL DEFAULT 'use_only', -- 'use_only' | 'use_and_save' | 'denied'
    require_per_use_approval INTEGER NOT NULL DEFAULT 0,
    expires_at_ms INTEGER,
    last_used_at_ms INTEGER,
    last_used_by_bot TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_browser_secret_provider_item
    ON browser_secret_policies (provider_id, external_item_id);
CREATE INDEX idx_browser_secret_policies_scope
    ON browser_secret_policies (scope, bot_id, project_id);

CREATE TABLE browser_secret_cache (
    provider_id TEXT NOT NULL,
    external_item_id TEXT NOT NULL,
    meta_json TEXT NOT NULL,    -- strictly non-sensitive metadata (never secret bytes)
    fetched_at_ms INTEGER NOT NULL,
    PRIMARY KEY (provider_id, external_item_id)
);

CREATE TABLE browser_takeover_requests (
    request_id TEXT PRIMARY KEY,
    profile_id TEXT NOT NULL,
    tab_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    bot_id TEXT,
    project_id TEXT,
    reason TEXT NOT NULL,
    url TEXT NOT NULL,
    status TEXT NOT NULL,       -- 'pending' | 'active' | 'returned' | 'cancelled'
    user_note TEXT,
    created_at_ms INTEGER NOT NULL,
    resolved_at_ms INTEGER
);

CREATE INDEX idx_browser_takeover_status ON browser_takeover_requests (status, created_at_ms);
CREATE INDEX idx_browser_takeover_session ON browser_takeover_requests (session_id);
