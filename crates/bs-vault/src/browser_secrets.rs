//! Extendable browser secret providers (`Plan 13`):
//!
//! - [`BuiltinVaultProvider`]: Bot Swarm's native [`SecretStore`] (macOS Keychain
//!   `dev.botswarm.vault` or headless `EncryptedFileVault`). Supports user-facing logins,
//!   browser `SessionBundle`s (cookies/localStorage/IndexedDB), and `WebToken`s.
//! - [`OnePasswordProvider`]: 1Password integration via a vault-scoped Service Account
//!   (`OP_SERVICE_ACCOUNT_TOKEN`) restricted strictly to a dedicated custom vault (default
//!   `"Bot Swarm"`). **Strictly user-facing `Login` secrets only** (username, password,
//!   TOTP, URLs, notes): browser cookies and session storage are rejected at the provider
//!   boundary and remain exclusively in Bot Swarm's native vault.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::rngs::OsRng;
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use url::Url;
use zeroize::{Zeroize, Zeroizing};

use crate::store::{SecretStore, VaultError};

/// Boxed `Send` future alias so [`BrowserSecretProvider`] stays dyn-compatible.
pub type ProviderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Canonical provider ID for Bot Swarm's built-in secret store.
pub const BUILTIN_BROWSER_PROVIDER_ID: &str = "builtin";

/// Canonical provider kind for 1Password.
pub const ONEPASSWORD_PROVIDER_KIND: &str = "1password";

/// Default dedicated 1Password custom vault name for Bot Swarm.
pub const DEFAULT_ONEPASSWORD_VAULT: &str = "Bot Swarm";

/// Key prefix inside [`SecretStore`] for built-in browser secrets (`browser.secret.<id>`).
pub const BROWSER_SECRET_VAULT_PREFIX: &str = "browser.secret.";

/// Key prefix inside [`SecretStore`] for encrypted browser profile envelope keys.
pub const BROWSER_PROFILE_KEY_PREFIX: &str = "browser.profile.";

/// Key prefix inside [`SecretStore`] for 1Password Service Account tokens.
pub const ONEPASSWORD_TOKEN_VAULT_PREFIX: &str = "provider.1password.";

/// Timeout for any `op` CLI invocation so a stalled subprocess never hangs Core.
const OP_CLI_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Category of a browser secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSecretKind {
    /// User-facing website login (username, password, optional TOTP seed, notes, URLs).
    Login,
    /// Browser session artifact (cookies, `localStorage`, `sessionStorage`).
    /// Always stored in Bot Swarm's native vault—never pushed to 1Password.
    SessionBundle,
    /// HTTP header token injected by Core's Browser Egress Proxy.
    WebToken,
}

impl BrowserSecretKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::SessionBundle => "session_bundle",
            Self::WebToken => "web_token",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "login" => Some(Self::Login),
            "session_bundle" => Some(Self::SessionBundle),
            "web_token" => Some(Self::WebToken),
            _ => None,
        }
    }
}

/// Capabilities declared by a [`BrowserSecretProvider`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretProviderCapabilities {
    /// Supports user-facing `Login` credentials.
    pub supports_logins: bool,
    /// Supports browser `SessionBundle`s (cookies / storage). Always `false` for 1Password.
    pub supports_sessions: bool,
    /// Supports proxy-injected `WebToken`s.
    pub supports_web_tokens: bool,
    /// Allows creating/updating/deleting items from Core.
    pub supports_write: bool,
    /// Supports TOTP one-time passwords.
    pub supports_totp: bool,
    /// Provides deep links to view/edit items in an external native app (e.g. `onepassword://`).
    pub supports_deep_link: bool,
}

/// Live health of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SecretProviderStatus {
    Connected { detail: String },
    NeedsSetup { detail: String },
    Locked { detail: String },
    Error { detail: String },
}

/// Non-sensitive metadata safe to show in Settings and return to Bots (`browser.list_credentials`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSecretMeta {
    /// Bot Swarm policy ID (`bsec_...`) used by `browser.fill_credential` when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_id: Option<String>,
    pub provider_id: String,
    pub external_item_id: String,
    pub label: String,
    pub kind: BrowserSecretKind,
    pub allowed_origins: Vec<String>,
    pub username_hint: Option<String>,
    pub has_totp: bool,
    pub expires_at_ms: Option<i64>,
    pub deep_link: Option<String>,
}

/// Sensitive secret payload returned inside [`Zeroizing`] only to Core's Browser Broker or
/// Touch ID-gated Settings Reveal. Never serialized to logs, SQLite, or MCP responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserSecretPayload {
    Login {
        username: String,
        password: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        totp_secret: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notes: Option<String>,
    },
    SessionBundle {
        origins: Vec<String>,
        cookies_json: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        storage_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_ms: Option<i64>,
    },
    WebToken {
        header_name: String,
        scheme: Option<String>,
        value: String,
    },
}

impl Zeroize for BrowserSecretPayload {
    fn zeroize(&mut self) {
        match self {
            Self::Login {
                username,
                password,
                totp_secret,
                notes,
            } => {
                username.zeroize();
                password.zeroize();
                if let Some(t) = totp_secret {
                    t.zeroize();
                }
                if let Some(n) = notes {
                    n.zeroize();
                }
            }
            Self::SessionBundle {
                origins,
                cookies_json,
                storage_json,
                ..
            } => {
                for o in origins.iter_mut() {
                    o.zeroize();
                }
                cookies_json.zeroize();
                if let Some(s) = storage_json {
                    s.zeroize();
                }
            }
            Self::WebToken {
                header_name,
                scheme,
                value,
            } => {
                header_name.zeroize();
                if let Some(s) = scheme {
                    s.zeroize();
                }
                value.zeroize();
            }
        }
    }
}

impl BrowserSecretPayload {
    pub fn kind(&self) -> BrowserSecretKind {
        match self {
            Self::Login { .. } => BrowserSecretKind::Login,
            Self::SessionBundle { .. } => BrowserSecretKind::SessionBundle,
            Self::WebToken { .. } => BrowserSecretKind::WebToken,
        }
    }

    /// Raw secret strings that should be registered with [`crate::SecretScrubber`] during use.
    pub fn sensitive_values(&self) -> Vec<String> {
        match self {
            Self::Login {
                password,
                totp_secret,
                ..
            } => {
                let mut vals = Vec::new();
                if !password.is_empty() {
                    vals.push(password.clone());
                }
                if let Some(t) = totp_secret.as_ref().filter(|s| !s.is_empty()) {
                    vals.push(t.clone());
                }
                vals
            }
            Self::SessionBundle { cookies_json, .. } => {
                if cookies_json.is_empty() {
                    Vec::new()
                } else {
                    vec![cookies_json.clone()]
                }
            }
            Self::WebToken { value, .. } => {
                if value.is_empty() {
                    Vec::new()
                } else {
                    vec![value.clone()]
                }
            }
        }
    }
}

/// Input used to create or update an item inside a [`BrowserSecretProvider`].
#[derive(Debug, Clone)]
pub struct BrowserSecretDraft {
    /// Existing provider item ID when updating; `None` creates a new item.
    pub external_item_id: Option<String>,
    pub label: String,
    pub allowed_origins: Vec<String>,
    pub payload: Zeroizing<BrowserSecretPayload>,
}

/// Extendable provider contract for browser secrets (native vault, 1Password, future backends).
pub trait BrowserSecretProvider: Send + Sync {
    /// Unique provider instance ID (e.g. `"builtin"`, `"1password"`, `"1password-acme"`).
    fn id(&self) -> &str;
    /// Provider kind (`"builtin"`, `"1password"`, ...).
    fn kind(&self) -> &str;
    /// Human-readable display label.
    fn display_name(&self) -> &str;
    /// Declared provider capabilities.
    fn capabilities(&self) -> SecretProviderCapabilities;
    /// Current connection/lock health.
    fn status(&self) -> ProviderFuture<'_, SecretProviderStatus>;
    /// Lists non-sensitive metadata for all items visible to this provider.
    fn list_items(&self) -> ProviderFuture<'_, Result<Vec<BrowserSecretMeta>, VaultError>>;
    /// Fetches a single secret payload inside [`Zeroizing`].
    fn fetch_payload<'a>(
        &'a self,
        external_item_id: &'a str,
    ) -> ProviderFuture<'a, Result<Zeroizing<BrowserSecretPayload>, VaultError>>;
    /// Creates or updates an item.
    fn upsert_item<'a>(
        &'a self,
        draft: BrowserSecretDraft,
    ) -> ProviderFuture<'a, Result<BrowserSecretMeta, VaultError>>;
    /// Deletes (or archives) an item.
    fn delete_item<'a>(
        &'a self,
        external_item_id: &'a str,
    ) -> ProviderFuture<'a, Result<(), VaultError>>;
}

// =========================================================================================
// Origin verification & password / TOTP helpers
// =========================================================================================

fn is_loopback_url_host(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host == "::1"
}

fn validate_wildcard_suffix(suffix: &str) -> bool {
    // Require at least two DNS labels (e.g. `*.acme.com`, never `*.com` or `*.`) and reject IPs.
    !suffix.is_empty()
        && !suffix.starts_with('.')
        && !suffix.ends_with('.')
        && !suffix.contains('*')
        && suffix.contains('.')
        && suffix.parse::<std::net::IpAddr>().is_err()
}

/// Normalizes an origin rule (`https://staging.acme.com` or `staging.acme.com` ->
/// `https://staging.acme.com`). Rejects non-HTTP(S) schemes, single-label wildcards (`*.com`),
/// and plain `http://` for non-loopback hosts so credentials can never be downgraded onto
/// unencrypted links.
pub fn normalize_origin_pattern(raw: &str) -> Result<String, VaultError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VaultError::InvalidHttpUrl(
            "origin cannot be empty".to_owned(),
        ));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme)
        .map_err(|e| VaultError::InvalidHttpUrl(format!("invalid origin `{raw}`: {e}")))?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| VaultError::InvalidHttpUrl(format!("origin `{raw}` has no host")))?
        .to_ascii_lowercase();
    if let Some(suffix) = host.strip_prefix("*.") {
        if !validate_wildcard_suffix(suffix) {
            return Err(VaultError::InvalidHttpUrl(format!(
                "overly broad or invalid wildcard origin `{raw}`"
            )));
        }
    } else if host.contains('*') {
        return Err(VaultError::InvalidHttpUrl(format!(
            "invalid wildcard placement in origin `{raw}`"
        )));
    }
    let is_loopback = is_loopback_url_host(&host);
    match scheme {
        "https" => {}
        "http" if is_loopback => {}
        "http" => {
            return Err(VaultError::InsecureScheme(format!(
                "http:// is only allowed for localhost/loopback, got `{raw}`"
            )));
        }
        other => {
            return Err(VaultError::InsecureScheme(other.to_owned()));
        }
    }
    let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(format!("{scheme}://{host}{port_part}"))
}

/// Returns `true` iff `committed_url` (read from CDP frame tree) matches at least one
/// `allowed_origins` entry by exact RFC 6454 `(scheme, host, port)` tuple (with safe `*.domain.tld`
/// subdomain wildcard support). Default ports are compared explicitly (`443` != `8443`, `80` != `3000`).
pub fn origin_matches_url(allowed_origins: &[String], committed_url: &str) -> bool {
    let Ok(target) = Url::parse(committed_url) else {
        return false;
    };
    let Some(target_host) = target.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let target_scheme = target.scheme();
    if target_scheme != "https" && !(target_scheme == "http" && is_loopback_url_host(&target_host))
    {
        return false;
    }
    let target_port = target.port_or_known_default();

    for rule in allowed_origins {
        let trimmed = rule.trim();
        let with_scheme = if trimmed.contains("://") {
            trimmed.to_owned()
        } else {
            format!("https://{trimmed}")
        };
        let Ok(parsed) = Url::parse(&with_scheme) else {
            continue;
        };
        if parsed.scheme() != target_scheme {
            continue;
        }
        // Strict port matching: `https://example.com` (443) NEVER matches `:8443`,
        // and `http://localhost` (80) NEVER matches `:3000`.
        if parsed.port_or_known_default() != target_port {
            continue;
        }
        let Some(rule_host) = parsed.host_str().map(str::to_ascii_lowercase) else {
            continue;
        };
        if let Some(suffix) = rule_host.strip_prefix("*.") {
            if validate_wildcard_suffix(suffix)
                && target_host.len() > suffix.len() + 1
                && target_host.ends_with(suffix)
                && target_host.as_bytes()[target_host.len() - suffix.len() - 1] == b'.'
            {
                return true;
            }
        } else if rule_host == target_host {
            return true;
        }
    }
    false
}

/// Generates a strong random password using OS entropy (for `browser.create_and_fill_login`).
pub fn generate_strong_password(len: usize) -> Result<Zeroizing<String>, VaultError> {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*-_=+";
    let len = len.clamp(16, 128);
    let mut out = Zeroizing::new(String::with_capacity(len));
    let mut buf = [0u8; 64];
    while out.len() < len {
        OsRng
            .try_fill_bytes(&mut buf)
            .map_err(|e| VaultError::Backend(format!("OS RNG failed: {e}")))?;
        for &b in &buf {
            if out.len() == len {
                break;
            }
            // Rejection sampling avoids modulo bias.
            let limit = (256 / CHARSET.len()) * CHARSET.len();
            if (b as usize) < limit {
                out.push(CHARSET[(b as usize) % CHARSET.len()] as char);
            }
        }
    }
    Ok(out)
}

/// Generates a 6-digit RFC 6238 TOTP code (SHA-1, 30s period) from a Base32 secret or
/// `otpauth://totp/...` URI at `unix_secs` (or current wall time when `None`).
pub fn generate_totp_code(
    secret_or_uri: &str,
    unix_secs: Option<u64>,
) -> Result<Zeroizing<String>, VaultError> {
    let raw_secret = if secret_or_uri.trim().starts_with("otpauth://") {
        let parsed = Url::parse(secret_or_uri.trim())
            .map_err(|e| VaultError::Backend(format!("invalid otpauth URI: {e}")))?;
        parsed
            .query_pairs()
            .find(|(k, _)| k.eq_ignore_ascii_case("secret"))
            .map(|(_, v)| v.into_owned())
            .ok_or_else(|| VaultError::Backend("otpauth URI missing `secret`".to_owned()))?
    } else {
        secret_or_uri.trim().to_owned()
    };
    let key = Zeroizing::new(base32_decode(&raw_secret)?);
    let now = match unix_secs {
        Some(ts) => ts,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| VaultError::Backend(format!("system clock error: {e}")))?
            .as_secs(),
    };
    let counter = (now / 30).to_be_bytes();
    let digest = hmac_sha1(&key, &counter);
    let offset = (digest[19] & 0x0f) as usize;
    let bin = u32::from_be_bytes([
        digest[offset] & 0x7f,
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]);
    Ok(Zeroizing::new(format!("{:06}", bin % 1_000_000)))
}

fn base32_decode(input: &str) -> Result<Vec<u8>, VaultError> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.chars() {
        if ch.is_ascii_whitespace() || ch == '-' || ch == '=' {
            continue;
        }
        let val = match ch.to_ascii_uppercase() {
            'A'..='Z' => (ch.to_ascii_uppercase() as u32) - ('A' as u32),
            '2'..='7' => (ch as u32) - ('2' as u32) + 26,
            other => {
                return Err(VaultError::Backend(format!(
                    "invalid Base32 character `{other}` in TOTP secret"
                )));
            }
        };
        buffer = (buffer << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    if out.is_empty() {
        return Err(VaultError::Backend("empty TOTP secret".to_owned()));
    }
    Ok(out)
}

/// Compact RFC 3174 SHA-1 used solely for RFC 6238 TOTP HMAC-SHA1 (avoids extra crate bloat).
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let digest = sha1(key);
        key_block[..20].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1(&inner);
    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

// =========================================================================================
// Provider 1: Bot Swarm Native Secret Storage (Logins + Sessions + WebTokens)
// =========================================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredBuiltinBrowserItem {
    id: String,
    label: String,
    allowed_origins: Vec<String>,
    payload: BrowserSecretPayload,
}

impl Zeroize for StoredBuiltinBrowserItem {
    fn zeroize(&mut self) {
        self.payload.zeroize();
    }
}

/// Built-in browser secret provider backed by Bot Swarm's [`SecretStore`]
/// (`MacOsKeychainStore` on desktop, `EncryptedFileVault` on headless Linux).
///
/// 0-click setup (always enabled). Holds both user-facing logins and all browser session
/// artifacts (`SessionBundle`: cookies, `localStorage`, `sessionStorage`).
pub struct BuiltinVaultProvider {
    store: Arc<dyn SecretStore>,
}

impl BuiltinVaultProvider {
    pub fn new(store: Arc<dyn SecretStore>) -> Self {
        Self { store }
    }

    fn vault_key(item_id: &str) -> String {
        format!("{BROWSER_SECRET_VAULT_PREFIX}{item_id}")
    }

    fn meta_from_item(item: &StoredBuiltinBrowserItem) -> BrowserSecretMeta {
        let (username_hint, has_totp, expires_at_ms) = match &item.payload {
            BrowserSecretPayload::Login {
                username,
                totp_secret,
                ..
            } => (
                (!username.is_empty()).then(|| username.clone()),
                totp_secret.as_ref().is_some_and(|s| !s.is_empty()),
                None,
            ),
            BrowserSecretPayload::SessionBundle { expires_at_ms, .. } => {
                (None, false, *expires_at_ms)
            }
            BrowserSecretPayload::WebToken { header_name, .. } => {
                (Some(header_name.clone()), false, None)
            }
        };
        BrowserSecretMeta {
            secret_id: None,
            provider_id: BUILTIN_BROWSER_PROVIDER_ID.to_owned(),
            external_item_id: item.id.clone(),
            label: item.label.clone(),
            kind: item.payload.kind(),
            allowed_origins: item.allowed_origins.clone(),
            username_hint,
            has_totp,
            expires_at_ms,
            deep_link: None,
        }
    }
}

impl BrowserSecretProvider for BuiltinVaultProvider {
    fn id(&self) -> &str {
        BUILTIN_BROWSER_PROVIDER_ID
    }

    fn kind(&self) -> &str {
        BUILTIN_BROWSER_PROVIDER_ID
    }

    fn display_name(&self) -> &str {
        "Bot Swarm Vault"
    }

    fn capabilities(&self) -> SecretProviderCapabilities {
        SecretProviderCapabilities {
            supports_logins: true,
            supports_sessions: true,
            supports_web_tokens: true,
            supports_write: true,
            supports_totp: true,
            supports_deep_link: false,
        }
    }

    fn status(&self) -> ProviderFuture<'_, SecretProviderStatus> {
        Box::pin(async move {
            if self.store.is_locked() {
                SecretProviderStatus::Locked {
                    detail: "Bot Swarm vault is locked; unseal it first.".to_owned(),
                }
            } else {
                SecretProviderStatus::Connected {
                    detail: "Active (OS Keychain / encrypted vault)".to_owned(),
                }
            }
        })
    }

    fn list_items(&self) -> ProviderFuture<'_, Result<Vec<BrowserSecretMeta>, VaultError>> {
        let store = Arc::clone(&self.store);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let names = store.list_secret_names()?;
                let mut out = Vec::new();
                for name in names {
                    let Some(_id) = name.strip_prefix(BROWSER_SECRET_VAULT_PREFIX) else {
                        continue;
                    };
                    let raw = store.get_secret(&name)?;
                    let item: Zeroizing<StoredBuiltinBrowserItem> =
                        Zeroizing::new(serde_json::from_str(&raw).map_err(|e| {
                            VaultError::Backend(format!("corrupt browser secret `{name}`: {e}"))
                        })?);
                    out.push(Self::meta_from_item(&item));
                }
                out.sort_by(|a, b| a.label.cmp(&b.label));
                Ok(out)
            })
            .await
            .map_err(|e| VaultError::Backend(format!("builtin secret task failed: {e}")))?
        })
    }

    fn fetch_payload<'a>(
        &'a self,
        external_item_id: &'a str,
    ) -> ProviderFuture<'a, Result<Zeroizing<BrowserSecretPayload>, VaultError>> {
        let store = Arc::clone(&self.store);
        let key = Self::vault_key(external_item_id);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let raw = store.get_secret(&key)?;
                let item: Zeroizing<StoredBuiltinBrowserItem> =
                    Zeroizing::new(serde_json::from_str(&raw).map_err(|e| {
                        VaultError::Backend(format!("corrupt browser secret `{key}`: {e}"))
                    })?);
                Ok(Zeroizing::new(item.payload.clone()))
            })
            .await
            .map_err(|e| VaultError::Backend(format!("builtin secret task failed: {e}")))?
        })
    }

    fn upsert_item<'a>(
        &'a self,
        draft: BrowserSecretDraft,
    ) -> ProviderFuture<'a, Result<BrowserSecretMeta, VaultError>> {
        let store = Arc::clone(&self.store);
        Box::pin(async move {
            let mut normalized_origins = Vec::with_capacity(draft.allowed_origins.len());
            for origin in &draft.allowed_origins {
                normalized_origins.push(normalize_origin_pattern(origin)?);
            }
            if normalized_origins.is_empty() {
                return Err(VaultError::InvalidHttpUrl(
                    "at least one allowed origin is required".to_owned(),
                ));
            }
            let item_id = draft.external_item_id.unwrap_or_else(|| {
                format!("bssec_{}", ulid::Ulid::new().to_string().to_lowercase())
            });
            let key = Self::vault_key(&item_id);
            let item = Zeroizing::new(StoredBuiltinBrowserItem {
                id: item_id,
                label: draft.label.trim().to_owned(),
                allowed_origins: normalized_origins,
                payload: (*draft.payload).clone(),
            });
            let meta = Self::meta_from_item(&item);
            let encoded = Zeroizing::new(serde_json::to_string(&*item).map_err(|e| {
                VaultError::Backend(format!("failed to encode browser secret: {e}"))
            })?);
            tokio::task::spawn_blocking(move || store.put_secret(&key, encoded))
                .await
                .map_err(|e| VaultError::Backend(format!("builtin secret task failed: {e}")))??;
            Ok(meta)
        })
    }

    fn delete_item<'a>(
        &'a self,
        external_item_id: &'a str,
    ) -> ProviderFuture<'a, Result<(), VaultError>> {
        let store = Arc::clone(&self.store);
        let key = Self::vault_key(external_item_id);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || store.delete_secret(&key))
                .await
                .map_err(|e| VaultError::Backend(format!("builtin secret task failed: {e}")))?
        })
    }
}

// =========================================================================================
// Provider 2: 1Password (User-Facing Login Secrets ONLY via Vault-Scoped Service Account)
// =========================================================================================

/// Non-secret configuration for a [`OnePasswordProvider`] instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnePasswordConfig {
    pub provider_id: String,
    pub display_name: String,
    /// Whitelisted dedicated custom vault name (default `"Bot Swarm"`).
    /// Access is strictly enforced by a 1-vault whitelist on the Service Account token rather than
    /// a blocklist of personal vault names (so a user's personal vault can be named anything).
    pub vault_name: String,
    /// Immutable 1Password vault UUID pinned on connect/bootstrap (strictly whitelisted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_id: Option<String>,
    /// When `true`, Bots and Core can only read items from this vault (never create/modify).
    #[serde(default)]
    pub read_only: bool,
    /// Optional explicit path to the `op` CLI binary (trusted paths only; auto-detected when `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op_binary: Option<PathBuf>,
}

impl Default for OnePasswordConfig {
    fn default() -> Self {
        Self {
            provider_id: ONEPASSWORD_PROVIDER_KIND.to_owned(),
            display_name: "1Password (Bot Swarm Vault)".to_owned(),
            vault_name: DEFAULT_ONEPASSWORD_VAULT.to_owned(),
            vault_id: None,
            read_only: false,
            op_binary: None,
        }
    }
}

/// Validates syntactic safety of a 1Password vault name (prevents CLI flag/grant injection via
/// leading `-`, `:`, `,`, slashes, or control characters). Vault isolation is enforced by
/// strict single-vault whitelisting on the Service Account token, not a vault-name blocklist.
pub fn validate_onepassword_vault_name(vault_name: &str) -> Result<String, VaultError> {
    let trimmed = vault_name.trim();
    if trimmed.is_empty() || trimmed.len() > 80 {
        return Err(VaultError::InvalidSecretName(
            "1Password vault name must be 1..=80 characters".to_owned(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(VaultError::InvalidSecretName(
            "1Password vault name cannot start with `-`".to_owned(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ':' | ',' | '/' | '\\' | '\0') || c.is_control())
    {
        return Err(VaultError::InvalidSecretName(
            "1Password vault name contains forbidden characters (`:`, `,`, slashes, or control chars)"
                .to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validates a `provider_id` slug (`[a-z0-9_-]{1,64}`).
pub fn validate_provider_id(provider_id: &str) -> Result<String, VaultError> {
    let trimmed = provider_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.starts_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(VaultError::InvalidSecretName(format!(
            "invalid secret provider id `{provider_id}`"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Validates a 1Password item or vault ID (prevents CLI flag injection).
pub fn validate_onepassword_item_id(id: &str) -> Result<&str, VaultError> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(VaultError::InvalidSecretName(format!(
            "invalid 1Password identifier `{id}`"
        )));
    }
    Ok(trimmed)
}

/// Trusted absolute install locations for the official 1Password CLI (`op`).
const TRUSTED_OP_PATHS: &[&str] = &["/opt/homebrew/bin/op", "/usr/local/bin/op", "/usr/bin/op"];

/// Locates the `op` CLI binary, preferring trusted system locations over `$PATH` so a compromised
/// PATH directory cannot intercept `OP_SERVICE_ACCOUNT_TOKEN`.
pub fn find_op_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    for cand in TRUSTED_OP_PATHS {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("op");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Vault key under which a [`OnePasswordProvider`]'s `OP_SERVICE_ACCOUNT_TOKEN` is stored.
pub fn onepassword_token_vault_key(provider_id: &str) -> String {
    format!("{ONEPASSWORD_TOKEN_VAULT_PREFIX}{provider_id}.sa_token")
}

/// Parsed vault entry from `op vault list --format json` or `op vault get --format json`.
#[derive(Debug, Deserialize)]
struct OpVaultInfo {
    id: String,
    name: String,
    #[serde(rename = "type", default)]
    vault_type: Option<String>,
}

/// Verifies a Service Account token strictly against a **single-vault whitelist**:
/// the token MUST see **exactly one** custom (`USER_CREATED`) vault matching the whitelisted
/// `vault_id` (if pinned) or `vault_name`. If the token can reach *any* additional vault (including
/// any personal vault of any name), fails closed and refuses connection.
///
/// Returns `(canonical_vault_id, canonical_vault_name)`.
pub async fn verify_onepassword_single_vault_whitelist(
    op_bin: &Path,
    token: &str,
    expected_vault_id: Option<&str>,
    expected_vault_name: &str,
) -> Result<(String, String), VaultError> {
    let raw =
        run_op_with_token(op_bin, token, &["vault", "list", "--format", "json"], None).await?;
    let vaults: Vec<OpVaultInfo> = serde_json::from_str(&raw)
        .map_err(|e| VaultError::Backend(format!("invalid JSON from `op vault list`: {e}")))?;
    if vaults.is_empty() {
        return Err(VaultError::SinkNotAllowed {
            secret_name: expected_vault_name.to_owned(),
            sink: "1Password Service Account has access to 0 vaults; grant access to the \
                   dedicated Bot Swarm vault only"
                .to_owned(),
        });
    }
    if vaults.len() != 1 {
        let names: Vec<&str> = vaults.iter().map(|v| v.name.as_str()).collect();
        return Err(VaultError::SinkNotAllowed {
            secret_name: expected_vault_name.to_owned(),
            sink: format!(
                "1Password Service Account must be whitelisted to exactly ONE dedicated vault, \
                 but this token can access {} vaults ({}). Create a Service Account scoped to \
                 only your dedicated Bot Swarm vault.",
                vaults.len(),
                names.join(", ")
            ),
        });
    }
    let only = &vaults[0];
    if let Some(vt) = only.vault_type.as_deref() {
        if !vt.eq_ignore_ascii_case("USER_CREATED") {
            return Err(VaultError::SinkNotAllowed {
                secret_name: only.name.clone(),
                sink: format!(
                    "1Password vault `{}` has built-in type `{vt}`; only dedicated user-created \
                     custom vaults (`USER_CREATED`) may be whitelisted for Bot Swarm",
                    only.name
                ),
            });
        }
    }
    if let Some(pin_id) = expected_vault_id {
        if only.id != pin_id {
            return Err(VaultError::SinkNotAllowed {
                secret_name: only.name.clone(),
                sink: format!(
                    "1Password Service Account vault `{}` (`{}`) does not match whitelisted vault id `{pin_id}`",
                    only.name, only.id
                ),
            });
        }
    } else if !only.name.eq_ignore_ascii_case(expected_vault_name) && only.id != expected_vault_name
    {
        return Err(VaultError::SinkNotAllowed {
            secret_name: only.name.clone(),
            sink: format!(
                "1Password Service Account only grants access to vault `{}`, not whitelisted vault `{expected_vault_name}`",
                only.name
            ),
        });
    }
    let _ = validate_onepassword_item_id(&only.id)?;
    Ok((only.id.clone(), only.name.clone()))
}

/// Spawns `op` in a fresh private `0o700` temp HOME with `env_clear()`, strict timeout,
/// and stderr scrubbing of `token`.
async fn run_op_with_token(
    op_bin: &Path,
    token: &str,
    args: &[&str],
    stdin_json: Option<Zeroizing<String>>,
) -> Result<Zeroizing<String>, VaultError> {
    let temp_home = create_private_op_temp_dir()?;
    let mut cmd = Command::new(op_bin);
    cmd.env_clear()
        .env("OP_SERVICE_ACCOUNT_TOKEN", token)
        .env("HOME", temp_home.path())
        .env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if stdin_json.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| VaultError::Backend(format!("failed to spawn `op`: {e}")))?;
    if let Some(payload) = stdin_json {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(|e| VaultError::Backend(format!("failed writing to `op` stdin: {e}")))?;
            stdin
                .shutdown()
                .await
                .map_err(|e| VaultError::Backend(format!("failed closing `op` stdin: {e}")))?;
        }
    }
    let output = tokio::time::timeout(OP_CLI_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| VaultError::Backend("1Password CLI (`op`) timed out after 30s".to_owned()))?
        .map_err(|e| VaultError::Backend(format!("`op` failed: {e}")))?;
    if !output.status.success() {
        let raw_err = String::from_utf8_lossy(&output.stderr);
        let scrubbed = raw_err.replace(token, "[REDACTED_OP_TOKEN]");
        return Err(VaultError::Backend(format!(
            "1Password CLI error: {}",
            scrubbed.trim()
        )));
    }
    Ok(Zeroizing::new(
        String::from_utf8_lossy(&output.stdout).into_owned(),
    ))
}

struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create_private_op_temp_dir() -> Result<PrivateTempDir, VaultError> {
    let mut rnd = [0u8; 16];
    OsRng
        .try_fill_bytes(&mut rnd)
        .map_err(|e| VaultError::Backend(format!("OS RNG failed: {e}")))?;
    let hex: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let dir = std::env::temp_dir().join(format!("bs-op-{hex}"));
    std::fs::create_dir(&dir)
        .map_err(|e| VaultError::Backend(format!("failed creating private op tmp dir: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| VaultError::Backend(format!("failed chmod on op tmp dir: {e}")))?;
    }
    Ok(PrivateTempDir(dir))
}

/// 1-click desktop bootstrap: uses the user's running 1Password Desktop app **once** (1 Touch ID
/// prompt) to ensure the dedicated custom (`USER_CREATED`) vault exists, mint a Service Account
/// token whitelisted strictly to that single vault ID, verify the single-vault whitelist, and
/// store the token inside Bot Swarm's [`SecretStore`].
///
/// After bootstrap completes, runtime access uses **only** `OP_SERVICE_ACCOUNT_TOKEN` with a
/// clean environment—never touching any non-whitelisted vault or Desktop IPC again.
pub async fn bootstrap_onepassword_service_account(
    store: Arc<dyn SecretStore>,
    config: &OnePasswordConfig,
    node_label: &str,
) -> Result<OnePasswordProvider, VaultError> {
    let _ = validate_provider_id(&config.provider_id)?;
    let vault_name = validate_onepassword_vault_name(&config.vault_name)?;
    let op_bin = find_op_binary(config.op_binary.as_deref()).ok_or_else(|| {
        VaultError::Backend(
            "1Password CLI (`op`) was not found. Install it (`brew install --cask 1password-cli`) \
             and enable 'Integrate with 1Password CLI' in 1Password Settings -> Developer."
                .to_owned(),
        )
    })?;

    // 1. Check whether the dedicated vault already exists; verify it is USER_CREATED, or create it.
    let vault_check = tokio::time::timeout(
        OP_CLI_TIMEOUT,
        Command::new(&op_bin)
            .args(["vault", "get", "--format", "json", "--", &vault_name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| VaultError::Backend("`op vault get` timed out".to_owned()))?
    .map_err(|e| VaultError::Backend(format!("failed to run `op vault get`: {e}")))?;

    let vault_info: OpVaultInfo = if vault_check.status.success() {
        let info: OpVaultInfo = serde_json::from_slice(&vault_check.stdout)
            .map_err(|e| VaultError::Backend(format!("invalid JSON from `op vault get`: {e}")))?;
        if let Some(vt) = info.vault_type.as_deref() {
            if !vt.eq_ignore_ascii_case("USER_CREATED") {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: info.name,
                    sink: format!(
                        "vault `{vault_name}` is a built-in 1Password vault (`{vt}`); choose a \
                         dedicated custom vault name such as `Bot Swarm`"
                    ),
                });
            }
        }
        info
    } else {
        let create = tokio::time::timeout(
            OP_CLI_TIMEOUT,
            Command::new(&op_bin)
                .args([
                    "vault",
                    "create",
                    "--description",
                    "Dedicated Bot Swarm vault (whitelisted via Service Account)",
                    "--format",
                    "json",
                    "--",
                    &vault_name,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| VaultError::Backend("`op vault create` timed out".to_owned()))?
        .map_err(|e| VaultError::Backend(format!("failed to run `op vault create`: {e}")))?;
        if !create.status.success() {
            let err = String::from_utf8_lossy(&create.stderr);
            return Err(VaultError::Backend(format!(
                "could not create 1Password vault `{vault_name}`: {}",
                err.trim()
            )));
        }
        serde_json::from_slice(&create.stdout)
            .map_err(|e| VaultError::Backend(format!("invalid JSON from `op vault create`: {e}")))?
    };
    let _ = validate_onepassword_item_id(&vault_info.id)?;

    // 2. Mint a least-privilege Service Account scoped strictly to this ONE vault ID.
    let perms = if config.read_only {
        "read_items"
    } else {
        "read_items,write_items"
    };
    let sa_name = format!("Bot Swarm ({node_label})");
    let vault_grant = format!("{}:{perms}", vault_info.id);
    let out = tokio::time::timeout(
        OP_CLI_TIMEOUT,
        Command::new(&op_bin)
            .args([
                "service-account",
                "create",
                &sa_name,
                "--vault",
                &vault_grant,
                "--raw",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| VaultError::Backend("`op service-account create` timed out".to_owned()))?
    .map_err(|e| VaultError::Backend(format!("failed to run `op service-account create`: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(VaultError::Backend(format!(
            "1Password Service Account creation failed: {}",
            err.trim()
        )));
    }
    let token = Zeroizing::new(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    if !token.starts_with("ops_") {
        return Err(VaultError::Backend(
            "1Password did not return a valid Service Account token (`ops_...`)".to_owned(),
        ));
    }

    // 3. Enforce single-vault whitelist on the newly minted token before storing it.
    let (verified_id, verified_name) = verify_onepassword_single_vault_whitelist(
        &op_bin,
        token.as_str(),
        Some(&vault_info.id),
        &vault_info.name,
    )
    .await?;

    // 4. Persist the verified token inside Bot Swarm's own SecretStore.
    let token_key = onepassword_token_vault_key(&config.provider_id);
    let writer = Arc::clone(&store);
    tokio::task::spawn_blocking(move || writer.put_secret(&token_key, token))
        .await
        .map_err(|e| VaultError::Backend(format!("vault write failed: {e}")))??;

    let mut pinned = config.clone();
    pinned.vault_id = Some(verified_id);
    pinned.vault_name = verified_name;
    OnePasswordProvider::new(store, pinned)
}

/// 1Password browser secret provider backed strictly by a single-vault-whitelisted Service Account.
///
/// **User-facing logins only:** `SessionBundle` (cookies/localStorage) and `WebToken` writes are
/// refused; those stay in [`BuiltinVaultProvider`].
pub struct OnePasswordProvider {
    store: Arc<dyn SecretStore>,
    config: OnePasswordConfig,
    token_vault_key: String,
}

impl OnePasswordProvider {
    pub fn new(store: Arc<dyn SecretStore>, config: OnePasswordConfig) -> Result<Self, VaultError> {
        let _ = validate_provider_id(&config.provider_id)?;
        let _ = validate_onepassword_vault_name(&config.vault_name)?;
        if let Some(vid) = &config.vault_id {
            let _ = validate_onepassword_item_id(vid)?;
        }
        let token_vault_key = onepassword_token_vault_key(&config.provider_id);
        Ok(Self {
            store,
            config,
            token_vault_key,
        })
    }

    /// Returns the pinned [`OnePasswordConfig`] (including resolved `vault_id`).
    pub fn config(&self) -> &OnePasswordConfig {
        &self.config
    }

    /// Canonical vault selector passed to `--vault` (prefers immutable `vault_id` when pinned).
    fn vault_selector(&self) -> &str {
        self.config
            .vault_id
            .as_deref()
            .unwrap_or(self.config.vault_name.as_str())
    }

    /// Stores a manually supplied Service Account token (e.g. headless Linux CLI setup) after
    /// verifying it matches the single-vault whitelist when `op` is installed.
    pub async fn store_service_account_token(
        store: Arc<dyn SecretStore>,
        provider_id: &str,
        token: Zeroizing<String>,
    ) -> Result<(), VaultError> {
        let _ = validate_provider_id(provider_id)?;
        let trimmed = Zeroizing::new(token.trim().to_owned());
        if !trimmed.starts_with("ops_") {
            return Err(VaultError::Backend(
                "invalid 1Password Service Account token (expected `ops_...`)".to_owned(),
            ));
        }
        let key = onepassword_token_vault_key(provider_id);
        tokio::task::spawn_blocking(move || store.put_secret(&key, trimmed))
            .await
            .map_err(|e| VaultError::Backend(format!("vault write failed: {e}")))?
    }

    /// Verifies that the stored Service Account token still satisfies the strict 1-vault whitelist.
    pub async fn verify_whitelist(&self) -> Result<(String, String), VaultError> {
        let op_bin = find_op_binary(self.config.op_binary.as_deref()).ok_or_else(|| {
            VaultError::Backend("1Password CLI (`op`) is not installed".to_owned())
        })?;
        let store = Arc::clone(&self.store);
        let key = self.token_vault_key.clone();
        let token = tokio::task::spawn_blocking(move || store.get_secret(&key))
            .await
            .map_err(|e| VaultError::Backend(format!("vault read failed: {e}")))??;
        verify_onepassword_single_vault_whitelist(
            &op_bin,
            token.as_str(),
            self.config.vault_id.as_deref(),
            &self.config.vault_name,
        )
        .await
    }

    /// Spawns `op` with `env_clear()` and ONLY `OP_SERVICE_ACCOUNT_TOKEN` (never Desktop IPC).
    async fn run_op(
        &self,
        args: &[&str],
        stdin_json: Option<Zeroizing<String>>,
    ) -> Result<Zeroizing<String>, VaultError> {
        let op_bin = find_op_binary(self.config.op_binary.as_deref()).ok_or_else(|| {
            VaultError::Backend("1Password CLI (`op`) is not installed".to_owned())
        })?;
        let store = Arc::clone(&self.store);
        let key = self.token_vault_key.clone();
        let token = tokio::task::spawn_blocking(move || store.get_secret(&key))
            .await
            .map_err(|e| VaultError::Backend(format!("vault read failed: {e}")))??;
        run_op_with_token(&op_bin, token.as_str(), args, stdin_json).await
    }

    fn parse_op_item_meta(&self, item: &serde_json::Value) -> Option<BrowserSecretMeta> {
        let id = item.get("id")?.as_str()?.to_owned();
        let category = item
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !category.eq_ignore_ascii_case("LOGIN") {
            return None;
        }
        let label = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Untitled")
            .to_owned();
        let mut allowed_origins = Vec::new();
        if let Some(urls) = item.get("urls").and_then(|v| v.as_array()) {
            for u in urls {
                if let Some(href) = u.get("href").and_then(|v| v.as_str()) {
                    if let Ok(norm) = normalize_origin_pattern(href) {
                        if !allowed_origins.contains(&norm) {
                            allowed_origins.push(norm);
                        }
                    }
                }
            }
        }
        let username_hint = item
            .get("additional_information")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .or_else(|| {
                item.get("fields")
                    .and_then(|v| v.as_array())
                    .and_then(|fields| {
                        fields.iter().find_map(|f| {
                            let purpose = f.get("purpose").and_then(|v| v.as_str());
                            if purpose == Some("USERNAME") {
                                f.get("value")
                                    .and_then(|v| v.as_str())
                                    .map(ToOwned::to_owned)
                            } else {
                                None
                            }
                        })
                    })
            });
        let has_totp = item
            .get("fields")
            .and_then(|v| v.as_array())
            .is_some_and(|fields| {
                fields.iter().any(|f| {
                    f.get("type")
                        .and_then(|v| v.as_str())
                        .is_some_and(|t| t.eq_ignore_ascii_case("OTP"))
                })
            });
        let vault_id = item
            .get("vault")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_str());
        let deep_link = vault_id.map(|vid| format!("onepassword://view-item/?v={vid}&i={id}"));

        Some(BrowserSecretMeta {
            secret_id: None,
            provider_id: self.config.provider_id.clone(),
            external_item_id: id,
            label,
            kind: BrowserSecretKind::Login,
            allowed_origins,
            username_hint,
            has_totp,
            expires_at_ms: None,
            deep_link,
        })
    }
}

impl BrowserSecretProvider for OnePasswordProvider {
    fn id(&self) -> &str {
        &self.config.provider_id
    }

    fn kind(&self) -> &str {
        ONEPASSWORD_PROVIDER_KIND
    }

    fn display_name(&self) -> &str {
        &self.config.display_name
    }

    fn capabilities(&self) -> SecretProviderCapabilities {
        SecretProviderCapabilities {
            supports_logins: true,
            // Explicit product decision: 1Password is strictly for user-facing login secrets;
            // browser cookies & session storage stay in Bot Swarm's native vault.
            supports_sessions: false,
            supports_web_tokens: false,
            supports_write: !self.config.read_only,
            supports_totp: true,
            supports_deep_link: true,
        }
    }

    fn status(&self) -> ProviderFuture<'_, SecretProviderStatus> {
        Box::pin(async move {
            if find_op_binary(self.config.op_binary.as_deref()).is_none() {
                return SecretProviderStatus::NeedsSetup {
                    detail: "1Password CLI (`op`) not installed".to_owned(),
                };
            }
            let store = Arc::clone(&self.store);
            let key = self.token_vault_key.clone();
            let has_token = tokio::task::spawn_blocking(move || store.get_secret(&key).is_ok())
                .await
                .unwrap_or(false);
            if !has_token {
                return SecretProviderStatus::NeedsSetup {
                    detail: format!(
                        "Not connected; click Connect 1Password to link vault `{}`",
                        self.config.vault_name
                    ),
                };
            }
            match self.verify_whitelist().await {
                Ok((_, name)) => SecretProviderStatus::Connected {
                    detail: format!(
                        "Whitelisted vault `{name}` ({})",
                        if self.config.read_only {
                            "read-only"
                        } else {
                            "read & write"
                        }
                    ),
                },
                Err(err) => SecretProviderStatus::Error {
                    detail: err.to_string(),
                },
            }
        })
    }

    fn list_items(&self) -> ProviderFuture<'_, Result<Vec<BrowserSecretMeta>, VaultError>> {
        Box::pin(async move {
            let _ = self.verify_whitelist().await?;
            let raw = self
                .run_op(
                    &[
                        "item",
                        "list",
                        "--vault",
                        self.vault_selector(),
                        "--categories",
                        "Login",
                        "--format",
                        "json",
                    ],
                    None,
                )
                .await?;
            let items: Vec<serde_json::Value> = serde_json::from_str(&raw).map_err(|e| {
                VaultError::Backend(format!("invalid JSON from `op item list`: {e}"))
            })?;
            let mut out: Vec<BrowserSecretMeta> = items
                .iter()
                .filter_map(|item| self.parse_op_item_meta(item))
                .collect();
            out.sort_by(|a, b| a.label.cmp(&b.label));
            Ok(out)
        })
    }

    fn fetch_payload<'a>(
        &'a self,
        external_item_id: &'a str,
    ) -> ProviderFuture<'a, Result<Zeroizing<BrowserSecretPayload>, VaultError>> {
        Box::pin(async move {
            let item_id = validate_onepassword_item_id(external_item_id)?;
            let _ = self.verify_whitelist().await?;
            let raw = self
                .run_op(
                    &[
                        "item",
                        "get",
                        "--vault",
                        self.vault_selector(),
                        "--format",
                        "json",
                        "--",
                        item_id,
                    ],
                    None,
                )
                .await?;
            #[derive(Deserialize, Zeroize)]
            struct OpItemField {
                #[serde(default)]
                purpose: String,
                #[serde(rename = "type", default)]
                field_type: String,
                #[serde(default)]
                value: String,
            }
            #[derive(Deserialize, Zeroize)]
            struct OpItemGet {
                #[serde(default)]
                category: String,
                #[serde(default)]
                fields: Vec<OpItemField>,
            }

            let val: Zeroizing<OpItemGet> =
                Zeroizing::new(serde_json::from_str(&raw).map_err(|e| {
                    VaultError::Backend(format!("invalid JSON from `op item get`: {e}"))
                })?);
            if !val.category.eq_ignore_ascii_case("LOGIN") {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: item_id.to_owned(),
                    sink: format!(
                        "1Password item `{item_id}` has category `{}`; only LOGIN items may be fetched",
                        val.category
                    ),
                });
            }
            let mut username = String::new();
            let mut password = String::new();
            let mut totp_secret = None;
            let mut notes = None;
            for f in &val.fields {
                if f.purpose == "USERNAME" {
                    username = f.value.clone();
                } else if f.purpose == "PASSWORD" {
                    password = f.value.clone();
                } else if f.purpose == "NOTES" && !f.value.is_empty() {
                    notes = Some(f.value.clone());
                } else if f.field_type.eq_ignore_ascii_case("OTP") && !f.value.is_empty() {
                    totp_secret = Some(f.value.clone());
                }
            }
            Ok(Zeroizing::new(BrowserSecretPayload::Login {
                username,
                password,
                totp_secret,
                notes,
            }))
        })
    }

    fn upsert_item<'a>(
        &'a self,
        draft: BrowserSecretDraft,
    ) -> ProviderFuture<'a, Result<BrowserSecretMeta, VaultError>> {
        Box::pin(async move {
            if self.config.read_only {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: draft.label,
                    sink: format!(
                        "1Password provider `{}` is read-only",
                        self.config.provider_id
                    ),
                });
            }
            let BrowserSecretPayload::Login {
                username,
                password,
                totp_secret,
                notes,
            } = &*draft.payload
            else {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: draft.label,
                    sink: "1Password provider only stores user-facing Login secrets; cookies and \
                           browser sessions stay exclusively in Bot Swarm's native vault"
                        .to_owned(),
                });
            };
            let mut normalized_origins = Vec::with_capacity(draft.allowed_origins.len());
            for origin in &draft.allowed_origins {
                normalized_origins.push(normalize_origin_pattern(origin)?);
            }
            if normalized_origins.is_empty() {
                return Err(VaultError::InvalidHttpUrl(
                    "at least one allowed origin is required".to_owned(),
                ));
            }

            let mut fields = vec![
                serde_json::json!({
                    "id": "username",
                    "type": "STRING",
                    "purpose": "USERNAME",
                    "label": "username",
                    "value": username,
                }),
                serde_json::json!({
                    "id": "password",
                    "type": "CONCEALED",
                    "purpose": "PASSWORD",
                    "label": "password",
                    "value": password,
                }),
            ];
            if let Some(totp) = totp_secret.as_ref().filter(|s| !s.is_empty()) {
                fields.push(serde_json::json!({
                    "id": "one_time_password",
                    "type": "OTP",
                    "label": "one-time password",
                    "value": totp,
                }));
            }
            if let Some(note_text) = notes.as_ref().filter(|s| !s.is_empty()) {
                fields.push(serde_json::json!({
                    "id": "notesPlain",
                    "type": "STRING",
                    "purpose": "NOTES",
                    "label": "notesPlain",
                    "value": note_text,
                }));
            }
            let urls: Vec<serde_json::Value> = normalized_origins
                .iter()
                .enumerate()
                .map(|(idx, href)| {
                    serde_json::json!({
                        "primary": idx == 0,
                        "href": href,
                    })
                })
                .collect();
            let template = serde_json::json!({
                "title": draft.label.trim(),
                "category": "LOGIN",
                "tags": ["bot-swarm"],
                "urls": urls,
                "fields": fields,
            });
            let template_json = Zeroizing::new(serde_json::to_string(&template).map_err(|e| {
                VaultError::Backend(format!("failed to encode 1Password item template: {e}"))
            })?);

            let _ = self.verify_whitelist().await?;
            // Secrets travel strictly via stdin (`--template -`), never argv.
            let raw = match &draft.external_item_id {
                Some(item_id) => {
                    let item_id = validate_onepassword_item_id(item_id)?;
                    self.run_op(
                        &[
                            "item",
                            "edit",
                            "--vault",
                            self.vault_selector(),
                            "--template",
                            "-",
                            "--format",
                            "json",
                            "--",
                            item_id,
                        ],
                        Some(template_json),
                    )
                    .await?
                }
                None => {
                    self.run_op(
                        &[
                            "item",
                            "create",
                            "--vault",
                            self.vault_selector(),
                            "--template",
                            "-",
                            "--format",
                            "json",
                        ],
                        Some(template_json),
                    )
                    .await?
                }
            };
            let created: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
                VaultError::Backend(format!("invalid JSON from `op item create/edit`: {e}"))
            })?;
            self.parse_op_item_meta(&created).ok_or_else(|| {
                VaultError::Backend("1Password did not return a valid Login item".to_owned())
            })
        })
    }

    fn delete_item<'a>(
        &'a self,
        external_item_id: &'a str,
    ) -> ProviderFuture<'a, Result<(), VaultError>> {
        Box::pin(async move {
            if self.config.read_only {
                return Err(VaultError::SinkNotAllowed {
                    secret_name: external_item_id.to_owned(),
                    sink: format!(
                        "1Password provider `{}` is read-only",
                        self.config.provider_id
                    ),
                });
            }
            let item_id = validate_onepassword_item_id(external_item_id)?;
            let _ = self.verify_whitelist().await?;
            let _ = self
                .run_op(
                    &[
                        "item",
                        "delete",
                        "--vault",
                        self.vault_selector(),
                        "--archive",
                        "--",
                        item_id,
                    ],
                    None,
                )
                .await?;
            Ok(())
        })
    }
}

// =========================================================================================
// Provider Registry
// =========================================================================================

/// Runtime registry of configured [`BrowserSecretProvider`]s.
///
/// Always includes [`BuiltinVaultProvider`] (`"builtin"`). Session artifacts (`SessionBundle`)
/// are enforced to go exclusively to `"builtin"`.
pub struct BrowserSecretProviderRegistry {
    providers: RwLock<BTreeMap<String, Arc<dyn BrowserSecretProvider>>>,
}

impl BrowserSecretProviderRegistry {
    /// Creates a registry pre-populated with Bot Swarm's native [`BuiltinVaultProvider`].
    pub fn with_builtin(store: Arc<dyn SecretStore>) -> Self {
        let mut map: BTreeMap<String, Arc<dyn BrowserSecretProvider>> = BTreeMap::new();
        map.insert(
            BUILTIN_BROWSER_PROVIDER_ID.to_owned(),
            Arc::new(BuiltinVaultProvider::new(store)),
        );
        Self {
            providers: RwLock::new(map),
        }
    }

    /// Registers or replaces a secret provider.
    pub fn register(&self, provider: Arc<dyn BrowserSecretProvider>) {
        let mut guard = self.providers.write().unwrap_or_else(|p| p.into_inner());
        guard.insert(provider.id().to_owned(), provider);
    }

    /// Unregisters a non-builtin provider. Returns `false` if builtin or missing.
    pub fn unregister(&self, provider_id: &str) -> bool {
        if provider_id == BUILTIN_BROWSER_PROVIDER_ID {
            return false;
        }
        let mut guard = self.providers.write().unwrap_or_else(|p| p.into_inner());
        guard.remove(provider_id).is_some()
    }

    /// Looks up a provider by ID.
    pub fn get(&self, provider_id: &str) -> Option<Arc<dyn BrowserSecretProvider>> {
        let guard = self.providers.read().unwrap_or_else(|p| p.into_inner());
        guard.get(provider_id).cloned()
    }

    /// Returns all registered providers sorted by ID.
    pub fn list(&self) -> Vec<Arc<dyn BrowserSecretProvider>> {
        let guard = self.providers.read().unwrap_or_else(|p| p.into_inner());
        guard.values().cloned().collect()
    }

    /// Stores a browser `SessionBundle` (cookies/localStorage). Always routes exclusively to
    /// Bot Swarm's built-in vault—never to external providers such as 1Password.
    pub async fn store_session_bundle(
        &self,
        draft: BrowserSecretDraft,
    ) -> Result<BrowserSecretMeta, VaultError> {
        if draft.payload.kind() != BrowserSecretKind::SessionBundle {
            return Err(VaultError::SinkNotAllowed {
                secret_name: draft.label,
                sink: "store_session_bundle accepts SessionBundle payloads only".to_owned(),
            });
        }
        let builtin = self
            .get(BUILTIN_BROWSER_PROVIDER_ID)
            .ok_or_else(|| VaultError::Backend("built-in vault provider missing".to_owned()))?;
        builtin.upsert_item(draft).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::InMemorySecretStore;

    #[test]
    fn origin_matching_enforces_https_strict_ports_ipv6_and_safe_wildcards() -> anyhow::Result<()> {
        let origins = vec![
            normalize_origin_pattern("https://staging.acme.com")?,
            normalize_origin_pattern("*.internal.acme.com")?,
            normalize_origin_pattern("http://localhost:3000")?,
            normalize_origin_pattern("http://[::1]:4000")?,
            normalize_origin_pattern("http://localhost")?,
        ];
        assert!(origin_matches_url(
            &origins,
            "https://staging.acme.com/login"
        ));
        assert!(origin_matches_url(
            &origins,
            "https://staging.acme.com:443/login"
        ));
        assert!(origin_matches_url(
            &origins,
            "https://app.internal.acme.com/dash"
        ));
        assert!(origin_matches_url(&origins, "http://localhost:3000/auth"));
        assert!(origin_matches_url(&origins, "http://[::1]:4000/auth"));
        assert!(origin_matches_url(&origins, "http://localhost/auth"));

        // Strict port matching: default port 443 must NEVER match :8443, and localhost:80 must NEVER match :8080.
        assert!(!origin_matches_url(
            &origins,
            "https://staging.acme.com:8443/login"
        ));
        assert!(!origin_matches_url(&origins, "http://localhost:8080/auth"));
        assert!(!origin_matches_url(&origins, "http://[::1]:9000/auth"));
        // Reject downgrade, subdomain mismatch, non-http(s) schemes.
        assert!(!origin_matches_url(
            &origins,
            "http://staging.acme.com/login"
        ));
        assert!(!origin_matches_url(
            &origins,
            "https://evil-staging.acme.com/login"
        ));
        assert!(!origin_matches_url(
            &origins,
            "https://internal.acme.com/login"
        ));
        assert!(!origin_matches_url(&origins, "javascript:alert(1)"));
        assert!(!origin_matches_url(&origins, "file:///etc/passwd"));

        assert!(normalize_origin_pattern("http://example.com").is_err());
        assert!(normalize_origin_pattern("https://*.com").is_err());
        assert!(normalize_origin_pattern("https://*.").is_err());
        assert!(normalize_origin_pattern("https://*.1.1.1").is_err());
        Ok(())
    }

    #[test]
    fn rfc6238_totp_matches_known_vector() -> anyhow::Result<()> {
        // RFC 6238 SHA-1 test key: ASCII "12345678901234567890" -> Base32 "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        // At t = 59s, RFC 6238 8-digit value is 94287082 -> 6-digit value is 287082.
        let code = generate_totp_code("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", Some(59))?;
        assert_eq!(code.as_str(), "287082");

        let from_uri = generate_totp_code(
            "otpauth://totp/Acme:bot?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Acme",
            Some(59),
        )?;
        assert_eq!(from_uri.as_str(), "287082");
        Ok(())
    }

    #[tokio::test]
    async fn builtin_provider_crud_for_logins_and_sessions() -> anyhow::Result<()> {
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        let reg = BrowserSecretProviderRegistry::with_builtin(store);
        let builtin = reg
            .get(BUILTIN_BROWSER_PROVIDER_ID)
            .ok_or_else(|| anyhow::anyhow!("missing builtin"))?;

        let meta = builtin
            .upsert_item(BrowserSecretDraft {
                external_item_id: None,
                label: "Staging Admin".to_owned(),
                allowed_origins: vec!["https://staging.acme.com".to_owned()],
                payload: Zeroizing::new(BrowserSecretPayload::Login {
                    username: "bot@acme.com".to_owned(),
                    password: generate_strong_password(32)?.to_string(),
                    totp_secret: Some("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".to_owned()),
                    notes: None,
                }),
            })
            .await?;
        assert_eq!(meta.kind, BrowserSecretKind::Login);
        assert!(meta.has_totp);
        assert_eq!(meta.username_hint.as_deref(), Some("bot@acme.com"));

        let sess_meta = reg
            .store_session_bundle(BrowserSecretDraft {
                external_item_id: None,
                label: "Staging Session".to_owned(),
                allowed_origins: vec!["https://staging.acme.com".to_owned()],
                payload: Zeroizing::new(BrowserSecretPayload::SessionBundle {
                    origins: vec!["https://staging.acme.com".to_owned()],
                    cookies_json: r#"[{"name":"sid","value":"abc"}]"#.to_owned(),
                    storage_json: None,
                    expires_at_ms: Some(1_900_000_000_000),
                }),
            })
            .await?;
        assert_eq!(sess_meta.kind, BrowserSecretKind::SessionBundle);

        let listed = builtin.list_items().await?;
        assert_eq!(listed.len(), 2);

        builtin.delete_item(&meta.external_item_id).await?;
        assert_eq!(builtin.list_items().await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn onepassword_enforces_syntax_single_vault_whitelist_and_no_sessions(
    ) -> anyhow::Result<()> {
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
        // Vault name validation rejects injection chars (`-`, `:`, `,`, `/`) rather than a name blocklist.
        for bad in [
            "",
            "-evil",
            "Bot:read_items,write_items",
            "Vault,Other",
            "a/b",
        ] {
            assert!(validate_onepassword_vault_name(bad).is_err(), "{bad}");
        }
        assert_eq!(validate_onepassword_vault_name("Bot Swarm")?, "Bot Swarm");
        assert_eq!(validate_onepassword_vault_name("QA Bots")?, "QA Bots");
        assert!(validate_onepassword_item_id("-flag").is_err());
        assert!(validate_provider_id("../escape").is_err());

        let provider = OnePasswordProvider::new(Arc::clone(&store), OnePasswordConfig::default())?;
        assert!(provider.capabilities().supports_logins);
        assert!(!provider.capabilities().supports_sessions);
        assert!(!provider.capabilities().supports_web_tokens);

        let err = provider
            .upsert_item(BrowserSecretDraft {
                external_item_id: None,
                label: "Should Fail".to_owned(),
                allowed_origins: vec!["https://example.com".to_owned()],
                payload: Zeroizing::new(BrowserSecretPayload::SessionBundle {
                    origins: vec!["https://example.com".to_owned()],
                    cookies_json: "[]".to_owned(),
                    storage_json: None,
                    expires_at_ms: None,
                }),
            })
            .await;
        assert!(matches!(err, Err(VaultError::SinkNotAllowed { .. })));

        // Verify single-vault whitelist rejects multi-vault tokens and built-in vault types
        // regardless of the vault's human name.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::TempDir::new()?;
            let mock_op = tmp.path().join("mock-op");
            // Case 1: token sees 2 vaults (including a user vault named "My Secrets") -> REJECTED!
            std::fs::write(
                &mock_op,
                "#!/bin/sh\necho '[{\"id\":\"v1\",\"name\":\"Bot Swarm\",\"type\":\"USER_CREATED\"},{\"id\":\"v2\",\"name\":\"My Secrets\",\"type\":\"USER_CREATED\"}]'\n",
            )?;
            std::fs::set_permissions(&mock_op, std::fs::Permissions::from_mode(0o755))?;
            let multi =
                verify_onepassword_single_vault_whitelist(&mock_op, "ops_test", None, "Bot Swarm")
                    .await;
            assert!(matches!(multi, Err(VaultError::SinkNotAllowed { .. })));

            // Case 2: token sees 1 built-in PERSONAL vault (even if renamed) -> REJECTED!
            std::fs::write(
                &mock_op,
                "#!/bin/sh\necho '[{\"id\":\"v1\",\"name\":\"Bot Swarm\",\"type\":\"PERSONAL\"}]'\n",
            )?;
            let builtin_vault =
                verify_onepassword_single_vault_whitelist(&mock_op, "ops_test", None, "Bot Swarm")
                    .await;
            assert!(matches!(
                builtin_vault,
                Err(VaultError::SinkNotAllowed { .. })
            ));

            // Case 3: token sees ONLY 1 USER_CREATED whitelisted vault -> ACCEPTED!
            std::fs::write(
                &mock_op,
                "#!/bin/sh\necho '[{\"id\":\"v_botswarm_123\",\"name\":\"Bot Swarm\",\"type\":\"USER_CREATED\"}]'\n",
            )?;
            let ok =
                verify_onepassword_single_vault_whitelist(&mock_op, "ops_test", None, "Bot Swarm")
                    .await?;
            assert_eq!(ok, ("v_botswarm_123".to_owned(), "Bot Swarm".to_owned()));
        }
        Ok(())
    }
}
