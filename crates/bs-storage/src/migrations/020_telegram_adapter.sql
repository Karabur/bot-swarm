-- Telegram adapter: source tagging on group messages, per-bot Telegram accounts,
-- project-to-Telegram private group links, human Telegram users & yes/no access,
-- discovered chats/users, message dedupe/threading links, and one-click setup tokens.

ALTER TABLE group_messages ADD COLUMN source TEXT NOT NULL DEFAULT 'local';
ALTER TABLE group_messages ADD COLUMN source_meta_json TEXT;
ALTER TABLE group_messages ADD COLUMN attachments_json TEXT NOT NULL DEFAULT '[]';

CREATE TABLE telegram_bot_accounts (
    bot_id TEXT PRIMARY KEY,
    telegram_bot_user_id INTEGER NOT NULL,
    username TEXT NOT NULL,
    display_name TEXT NOT NULL,
    can_join_groups INTEGER NOT NULL DEFAULT 1,
    can_read_all_group_messages INTEGER NOT NULL DEFAULT 0,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_update_id INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    updated_at_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX idx_telegram_bot_accounts_tg_id
    ON telegram_bot_accounts (telegram_bot_user_id);

CREATE TABLE telegram_project_chats (
    project_id TEXT PRIMARY KEY,
    telegram_chat_id INTEGER NOT NULL UNIQUE,
    chat_title TEXT NOT NULL,
    chat_type TEXT NOT NULL DEFAULT 'supergroup',
    enabled INTEGER NOT NULL DEFAULT 1,
    relay_local_user_messages INTEGER NOT NULL DEFAULT 1,
    linked_by_bot_id TEXT,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE telegram_users (
    telegram_user_id INTEGER PRIMARY KEY,
    username TEXT,
    display_name TEXT NOT NULL,
    allowed INTEGER NOT NULL DEFAULT 1,
    allow_direct_messages INTEGER NOT NULL DEFAULT 1,
    allow_group_chats INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE telegram_user_project_access (
    telegram_user_id INTEGER NOT NULL REFERENCES telegram_users(telegram_user_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    allowed INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (telegram_user_id, project_id)
);

CREATE TABLE telegram_user_bot_access (
    telegram_user_id INTEGER NOT NULL REFERENCES telegram_users(telegram_user_id) ON DELETE CASCADE,
    bot_id TEXT NOT NULL,
    allowed INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (telegram_user_id, bot_id)
);

CREATE TABLE telegram_known_chats (
    telegram_chat_id INTEGER PRIMARY KEY,
    chat_title TEXT NOT NULL,
    chat_type TEXT NOT NULL,
    seen_by_bots_json TEXT NOT NULL DEFAULT '[]',
    last_seen_ms INTEGER NOT NULL
);

CREATE TABLE telegram_seen_users (
    telegram_user_id INTEGER PRIMARY KEY,
    username TEXT,
    display_name TEXT NOT NULL,
    last_chat_id INTEGER,
    last_chat_title TEXT,
    last_seen_ms INTEGER NOT NULL
);

CREATE TABLE telegram_message_links (
    telegram_chat_id INTEGER NOT NULL,
    telegram_message_id INTEGER NOT NULL,
    direction TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    bs_msg_id TEXT,
    bot_id TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (telegram_chat_id, telegram_message_id)
);

CREATE INDEX idx_telegram_message_links_bs_msg
    ON telegram_message_links (bs_msg_id);

CREATE TABLE telegram_setup_tokens (
    token TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    target_id TEXT,
    bot_id TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    used_at_ms INTEGER,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX idx_telegram_setup_tokens_expires
    ON telegram_setup_tokens (expires_at_ms);
