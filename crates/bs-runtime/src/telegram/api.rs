//! Minimal, self-contained Telegram Bot API HTTP client.
//!
//! Uses `reqwest` with an injectable `api_base` URL (`https://api.telegram.org` in production,
//! `http://127.0.0.1:<port>` in offline tests). Bot tokens are always redacted from any returned
//! error string so they never reach logs or UI error banners.

use reqwest::header::{HeaderValue, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use ulid::Ulid;

/// Official Telegram Bot API base URL.
pub const DEFAULT_TELEGRAM_API_BASE: &str = "https://api.telegram.org";

#[derive(Debug, Clone, Deserialize)]
pub struct TgResponse<T> {
    pub ok: bool,
    pub result: Option<T>,
    pub description: Option<String>,
    pub error_code: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgUser {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub can_join_groups: Option<bool>,
    #[serde(default)]
    pub can_read_all_group_messages: Option<bool>,
}

impl TgUser {
    /// Human-readable display name (`First Last`, falling back to `@username` or numeric ID).
    pub fn display_name(&self) -> String {
        let mut full = self.first_name.trim().to_owned();
        if let Some(last) = self.last_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !full.is_empty() {
                full.push(' ');
            }
            full.push_str(last);
        }
        if !full.is_empty() {
            return full;
        }
        if let Some(u) = self.username.as_deref().filter(|s| !s.is_empty()) {
            return format!("@{u}");
        }
        format!("Telegram User {}", self.id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgChat {
    pub id: i64,
    #[serde(rename = "type")]
    pub chat_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
}

impl TgChat {
    pub fn is_group(&self) -> bool {
        matches!(self.chat_type.as_str(), "group" | "supergroup")
    }

    pub fn is_private(&self) -> bool {
        self.chat_type == "private"
    }

    pub fn best_title(&self) -> String {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                self.username
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|u| format!("@{u}"))
            })
            .or_else(|| self.first_name.clone())
            .unwrap_or_else(|| format!("Chat {}", self.id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgMessageEntity {
    #[serde(rename = "type")]
    pub kind: String,
    pub offset: usize,
    pub length: usize,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgPhotoSize {
    pub file_id: String,
    #[serde(default)]
    pub file_unique_id: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgDocument {
    pub file_id: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgMessage {
    pub message_id: i64,
    #[serde(default)]
    pub from: Option<TgUser>,
    pub chat: TgChat,
    #[serde(default)]
    pub date: i64,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub entities: Vec<TgMessageEntity>,
    #[serde(default)]
    pub caption_entities: Vec<TgMessageEntity>,
    #[serde(default)]
    pub photo: Vec<TgPhotoSize>,
    #[serde(default)]
    pub document: Option<TgDocument>,
    #[serde(default)]
    pub reply_to_message: Option<Box<TgMessage>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgChatMemberUpdated {
    pub chat: TgChat,
    pub from: TgUser,
    #[serde(default)]
    pub date: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgUpdate {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<TgMessage>,
    #[serde(default)]
    pub my_chat_member: Option<TgChatMemberUpdated>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TgFile {
    pub file_id: String,
    #[serde(default)]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub file_path: Option<String>,
}

/// Telegram Bot API client.
#[derive(Debug, Clone)]
pub struct TelegramApiClient {
    api_base: String,
    http: reqwest::Client,
}

impl Default for TelegramApiClient {
    fn default() -> Self {
        Self::new(DEFAULT_TELEGRAM_API_BASE)
    }
}

impl TelegramApiClient {
    pub fn new(api_base: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            api_base: api_base.into().trim_end_matches('/').to_owned(),
            http,
        }
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    fn endpoint(&self, token: &str, method: &str) -> String {
        format!("{}/bot{token}/{method}", self.api_base)
    }

    fn sanitize(&self, token: &str, raw: impl std::fmt::Display) -> String {
        let s = raw.to_string();
        if token.is_empty() {
            s
        } else {
            s.replace(token, "<redacted>")
        }
    }

    async fn post_json<T: serde::de::DeserializeOwned>(
        &self,
        token: &str,
        method: &str,
        body: &serde_json::Value,
    ) -> Result<T, String> {
        let resp = self
            .http
            .post(self.endpoint(token, method))
            .json(body)
            .send()
            .await
            .map_err(|e| self.sanitize(token, format!("Telegram {method} request failed: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| self.sanitize(token, format!("Telegram {method} read failed: {e}")))?;
        let parsed: TgResponse<T> = serde_json::from_str(&text).map_err(|e| {
            self.sanitize(
                token,
                format!("Telegram {method} invalid JSON (HTTP {status}): {e}"),
            )
        })?;
        if parsed.ok {
            parsed
                .result
                .ok_or_else(|| format!("Telegram {method} returned ok=true without result"))
        } else {
            let desc = parsed
                .description
                .unwrap_or_else(|| format!("HTTP {status}"));
            let code = parsed
                .error_code
                .map(|c| format!(" (code {c})"))
                .unwrap_or_default();
            Err(self.sanitize(token, format!("Telegram {method} error{code}: {desc}")))
        }
    }

    pub async fn get_me(&self, token: &str) -> Result<TgUser, String> {
        self.post_json(token, "getMe", &serde_json::json!({})).await
    }

    pub async fn get_updates(
        &self,
        token: &str,
        offset: i64,
        timeout_secs: u32,
    ) -> Result<Vec<TgUpdate>, String> {
        self.post_json(
            token,
            "getUpdates",
            &serde_json::json!({
                "offset": offset,
                "timeout": timeout_secs,
                "allowed_updates": ["message", "my_chat_member"]
            }),
        )
        .await
    }

    pub async fn send_message(
        &self,
        token: &str,
        chat_id: i64,
        text: &str,
        parse_mode: Option<&str>,
        reply_to_message_id: Option<i64>,
    ) -> Result<TgMessage, String> {
        let mut payload = serde_json::json!({
            "chat_id": chat_id,
            "text": text,
        });
        if let Some(mode) = parse_mode {
            payload["parse_mode"] = serde_json::json!(mode);
        }
        if let Some(reply_id) = reply_to_message_id {
            payload["reply_parameters"] = serde_json::json!({
                "message_id": reply_id,
                "allow_sending_without_reply": true,
            });
        }
        self.post_json(token, "sendMessage", &payload).await
    }

    pub async fn send_chat_action(
        &self,
        token: &str,
        chat_id: i64,
        action: &str,
    ) -> Result<(), String> {
        let _: serde_json::Value = self
            .post_json(
                token,
                "sendChatAction",
                &serde_json::json!({
                    "chat_id": chat_id,
                    "action": action,
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn send_photo_url(
        &self,
        token: &str,
        chat_id: i64,
        photo_url: &str,
        caption: Option<&str>,
        parse_mode: Option<&str>,
        reply_to_message_id: Option<i64>,
    ) -> Result<TgMessage, String> {
        let mut payload = serde_json::json!({
            "chat_id": chat_id,
            "photo": photo_url,
        });
        if let Some(cap) = caption.filter(|c| !c.is_empty()) {
            payload["caption"] = serde_json::json!(cap);
            if let Some(mode) = parse_mode {
                payload["parse_mode"] = serde_json::json!(mode);
            }
        }
        if let Some(reply_id) = reply_to_message_id {
            payload["reply_parameters"] = serde_json::json!({
                "message_id": reply_id,
                "allow_sending_without_reply": true,
            });
        }
        self.post_json(token, "sendPhoto", &payload).await
    }

    /// Uploads a local image via `multipart/form-data` to Telegram's `sendPhoto` endpoint.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_photo_bytes(
        &self,
        token: &str,
        chat_id: i64,
        filename: &str,
        mime: &str,
        bytes: &[u8],
        caption: Option<&str>,
        parse_mode: Option<&str>,
        reply_to_message_id: Option<i64>,
    ) -> Result<TgMessage, String> {
        let boundary = format!("----bsTelegram{}", Ulid::new().to_string().to_lowercase());
        let mut body: Vec<u8> = Vec::with_capacity(bytes.len() + 512);

        push_text_part(&mut body, &boundary, "chat_id", &chat_id.to_string());
        if let Some(cap) = caption.filter(|c| !c.is_empty()) {
            push_text_part(&mut body, &boundary, "caption", cap);
            if let Some(mode) = parse_mode {
                push_text_part(&mut body, &boundary, "parse_mode", mode);
            }
        }
        if let Some(reply_id) = reply_to_message_id {
            let reply_json = serde_json::json!({
                "message_id": reply_id,
                "allow_sending_without_reply": true,
            })
            .to_string();
            push_text_part(&mut body, &boundary, "reply_parameters", &reply_json);
        }

        let safe_name: String = filename
            .chars()
            .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\\' | '/'))
            .collect();
        let safe_name = if safe_name.is_empty() {
            "image.png"
        } else {
            safe_name.as_str()
        };
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"photo\"; filename=\"{safe_name}\"\r\nContent-Type: {mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let content_type = HeaderValue::from_str(&format!(
            "multipart/form-data; boundary={boundary}"
        ))
        .map_err(|e| format!("invalid multipart header: {e}"))?;

        let resp = self
            .http
            .post(self.endpoint(token, "sendPhoto"))
            .header(CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(|e| self.sanitize(token, format!("Telegram sendPhoto failed: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| self.sanitize(token, format!("Telegram sendPhoto read failed: {e}")))?;
        let parsed: TgResponse<TgMessage> = serde_json::from_str(&text).map_err(|e| {
            self.sanitize(
                token,
                format!("Telegram sendPhoto invalid JSON (HTTP {status}): {e}"),
            )
        })?;
        if parsed.ok {
            parsed
                .result
                .ok_or_else(|| "Telegram sendPhoto returned ok=true without result".to_owned())
        } else {
            let desc = parsed
                .description
                .unwrap_or_else(|| format!("HTTP {status}"));
            Err(self.sanitize(token, format!("Telegram sendPhoto error: {desc}")))
        }
    }

    pub async fn get_file(&self, token: &str, file_id: &str) -> Result<TgFile, String> {
        self.post_json(
            token,
            "getFile",
            &serde_json::json!({ "file_id": file_id }),
        )
        .await
    }

    pub async fn download_file(
        &self,
        token: &str,
        file_path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, String> {
        let trimmed = file_path.trim_start_matches('/');
        if trimmed.is_empty() || trimmed.contains("..") {
            return Err("Telegram file path is invalid".to_owned());
        }
        let url = format!("{}/file/bot{token}/{trimmed}", self.api_base);
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| self.sanitize(token, format!("Telegram file download failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Telegram file download returned HTTP {}",
                resp.status()
            ));
        }
        if let Some(len) = resp.content_length() {
            if len as usize > max_bytes {
                return Err(format!(
                    "Telegram image exceeds the {} MiB limit",
                    max_bytes / (1024 * 1024)
                ));
            }
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| self.sanitize(token, format!("Telegram file read failed: {e}")))?;
        if bytes.len() > max_bytes {
            return Err(format!(
                "Telegram image exceeds the {} MiB limit",
                max_bytes / (1024 * 1024)
            ));
        }
        Ok(bytes.to_vec())
    }

    pub async fn export_chat_invite_link(&self, token: &str, chat_id: i64) -> Result<String, String> {
        self.post_json(
            token,
            "exportChatInviteLink",
            &serde_json::json!({ "chat_id": chat_id }),
        )
        .await
    }
}

fn push_text_part(buf: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    buf.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
    );
    buf.extend_from_slice(value.as_bytes());
    buf.extend_from_slice(b"\r\n");
}
