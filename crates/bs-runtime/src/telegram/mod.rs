//! Telegram adapter for team collaboration: per-bot Telegram accounts, Project group chat
//! linking, human user allowlist with simple Yes/No Project & Bot access, mentions/images/URLs,
//! and one-click deep-link setup.

pub mod api;
pub mod formatting;
pub mod service;

pub use api::{
    TelegramApiClient, TgChat, TgChatMemberUpdated, TgDocument, TgFile, TgMessage, TgMessageEntity,
    TgPhotoSize, TgUpdate, TgUser, DEFAULT_TELEGRAM_API_BASE,
};
pub use formatting::{
    convert_telegram_text_to_markdown, escape_telegram_html, extract_markdown_images,
    markdown_to_telegram_html, rewrite_mentions_for_telegram, split_telegram_chunks,
    ExtractedImage, TELEGRAM_MAX_CAPTION_CHARS, TELEGRAM_MAX_MESSAGE_CHARS,
};
pub use service::{
    parse_start_command_payload, telegram_bot_secret_name, TelegramAdapterSettings,
    TelegramBotAccountView, TelegramBotLiveStatus, TelegramService, TelegramSettingsView,
    TelegramSetupLink, UpsertTelegramUserInput, AUDIT_TELEGRAM, TELEGRAM_BOT_SECRET_PREFIX,
    TELEGRAM_SETTINGS_KEY,
};
