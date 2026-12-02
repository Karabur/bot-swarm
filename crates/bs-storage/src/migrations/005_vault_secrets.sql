-- Metadata of the vault secrets that Bots may use (T2.1, SEC-U3).
--
-- Never a secret value: the value lives in the secret store (Keychain or the encrypted vault).
-- The row holds the sink policy that decides where a placeholder for the secret may be
-- resolved. A Bot uses a secret only when its bot.toml lists the name in `allowed_secrets`.

CREATE TABLE IF NOT EXISTS vault_secrets (
    name TEXT PRIMARY KEY,
    -- JSON array of host names that may receive the secret over HTTPS.
    allowed_domains_json TEXT NOT NULL DEFAULT '[]',
    allow_sudo_askpass INTEGER NOT NULL DEFAULT 0,
    allow_ssh_key INTEGER NOT NULL DEFAULT 0,
    require_per_use_approval INTEGER NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
