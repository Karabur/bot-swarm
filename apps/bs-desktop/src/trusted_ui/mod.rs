//! Unspoofable Core-owned trusted UI windows (`core-palette`, `core-settings`, TouchID)
//! (`T6.4`). Approvals are shown by the skin (`<ApprovalPanel>` of the Skin SDK); Core checks
//! each decision ([`crate::ipc_commands::ensure_approval_caller`]).
//!
//! The Settings window (`core-settings`) shows several pages; its sidebar switches between
//! them. Each page keeps its own IPC rights: see [`SettingsSection`] and [`caller_label`].

pub mod palette_window;
pub mod providers_window;
pub mod settings_window;
pub mod touchid_macos;

use crate::error::{DesktopError, Result};
use crate::skin_protocol::{SkinAssetResponse, TRUSTED_CORE_CSP};
use tauri::WebviewWindow;

/// Trusted window label for the Core `Cmd+K` / `Cmd+Shift+Space` Command Palette.
pub const TRUSTED_WINDOW_PALETTE: &str = "core-palette";
/// Label of the Core Settings window. It is also the caller label of its Sandbox page (sandbox
/// deny list, CLI run mode).
pub const TRUSTED_WINDOW_SETTINGS: &str = "core-settings";

/// Caller label of the Settings page "Audit Log". No window has this label: see
/// [`caller_label`].
pub const TRUSTED_WINDOW_AUDIT: &str = "core-audit";

/// Caller label of the Settings page "Providers & Sign-in". No window has this label.
pub const TRUSTED_WINDOW_PROVIDERS: &str = "core-providers";

/// Caller label of the Settings page "SSH Keys". No window has this label.
pub const TRUSTED_WINDOW_SSH_KEYS: &str = "core-ssh-keys";

/// Caller label of the Settings page "Access & Security". No window has this label.
pub const TRUSTED_WINDOW_ACCESS: &str = "core-access";

/// Caller label of the Settings page "Browser & Secrets". No window has this label.
pub const TRUSTED_WINDOW_BROWSER: &str = "core-browser";

/// Caller label of the Settings page "MCP Servers". No window has this label.
pub const TRUSTED_WINDOW_MCP: &str = "core-mcp";

/// Caller label of the Settings page "Telegram". No window has this label.
pub const TRUSTED_WINDOW_TELEGRAM: &str = "core-telegram";

/// Trusted window label for the Core-owned interactive Browser Takeover window.
pub const TRUSTED_WINDOW_BROWSER_TAKEOVER: &str = "core-browser-takeover";

/// Caller label of a Settings window that shows no known page. It has no rights.
pub const SETTINGS_UNKNOWN_PAGE_LABEL: &str = "core-settings:unknown-page";

/// Host of the compiled-in trusted pages: `skin://core-trusted/<page>`.
pub const TRUSTED_ASSET_HOST: &str = "core-trusted";

/// Compiled-in command palette HTML (never overridable by `packages/local/`).
pub const PALETTE_HTML: &str = include_str!("../../trusted-assets/palette.html");

/// Compiled-in audit log viewer HTML (never overridable by `packages/local/`).
pub const AUDIT_HTML: &str = include_str!("../../trusted-assets/audit.html");

/// Compiled-in Settings HTML (never overridable by `packages/local/`).
pub const SETTINGS_HTML: &str = include_str!("../../trusted-assets/settings.html");

/// Compiled-in Providers & Sign-in HTML (never overridable by `packages/local/`).
pub const PROVIDERS_HTML: &str = include_str!("../../trusted-assets/providers.html");

/// Compiled-in SSH Keys HTML (never overridable by `packages/local/`).
pub const SSH_KEYS_HTML: &str = include_str!("../../trusted-assets/ssh-keys.html");

/// Compiled-in Access & Security HTML (never overridable by `packages/local/`).
pub const ACCESS_HTML: &str = include_str!("../../trusted-assets/access.html");

/// Compiled-in Browser & Secrets Settings HTML (never overridable by `packages/local/`).
pub const BROWSER_HTML: &str = include_str!("../../trusted-assets/browser.html");

/// Compiled-in MCP Servers Settings HTML (never overridable by `packages/local/`).
pub const MCP_HTML: &str = include_str!("../../trusted-assets/mcp.html");

/// Compiled-in Telegram Settings HTML (never overridable by `packages/local/`).
pub const TELEGRAM_HTML: &str = include_str!("../../trusted-assets/telegram.html");

/// Compiled-in Core Browser Takeover Window HTML (never overridable by `packages/local/`).
pub const BROWSER_TAKEOVER_HTML: &str = include_str!("../../trusted-assets/browser-takeover.html");

/// Styles that every Settings page shares. Core puts them into the page when it serves it.
pub const SETTINGS_SHELL_CSS: &str = include_str!("../../trusted-assets/settings-shell.css");
/// The Settings sidebar. Core puts it into every Settings page when it serves it.
pub const SETTINGS_NAV_HTML: &str = include_str!("../../trusted-assets/settings-nav.html");

/// Where a Settings page takes the shared styles.
const SHELL_STYLE_MARKER: &str = "<!-- settings-shell:style -->";
/// Where a Settings page takes the sidebar.
const SHELL_NAV_MARKER: &str = "<!-- settings-shell:nav -->";

/// A page of the Settings window.
///
/// Before the pages moved into one window, each was a window of its own, and its IPC commands
/// checked that window's label. The check is the same now: a command of a page works only
/// while the Settings window shows that page. [`SettingsSection::caller_label`] is the label
/// the commands check, and [`caller_label`] finds it for a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    /// Provider sign-in status, sign-in flows, sign-out; the first-run welcome.
    Providers,
    /// Access requests, grants, sandbox extensions, network mode, tokens and secrets.
    Access,
    /// Sandbox deny list and CLI run mode.
    Sandbox,
    /// Sandboxed browser settings, profiles, and secret providers (native vault + 1Password).
    Browser,
    /// Managed external MCP servers (global, per-project, per-bot) and auth.
    Mcp,
    /// Telegram team adapter: per-bot tokens, project private groups, allowed users & access.
    Telegram,
    /// Bot Swarm-owned SSH keys.
    SshKeys,
    /// Read-only audit log.
    Audit,
}

impl SettingsSection {
    /// Every page, in sidebar order.
    pub const ALL: [Self; 8] = [
        Self::Providers,
        Self::Access,
        Self::Sandbox,
        Self::Browser,
        Self::Mcp,
        Self::Telegram,
        Self::SshKeys,
        Self::Audit,
    ];

    /// The page a new Settings window shows when nobody asked for a page.
    pub const DEFAULT: Self = Self::Providers;

    /// File name of the page below `skin://core-trusted/`.
    pub fn page(self) -> &'static str {
        match self {
            Self::Providers => "providers.html",
            Self::Access => "access.html",
            Self::Sandbox => "settings.html",
            Self::Browser => "browser.html",
            Self::Mcp => "mcp.html",
            Self::Telegram => "telegram.html",
            Self::SshKeys => "ssh-keys.html",
            Self::Audit => "audit.html",
        }
    }

    /// The label the IPC commands of this page check.
    pub fn caller_label(self) -> &'static str {
        match self {
            Self::Providers => TRUSTED_WINDOW_PROVIDERS,
            Self::Access => TRUSTED_WINDOW_ACCESS,
            Self::Sandbox => TRUSTED_WINDOW_SETTINGS,
            Self::Browser => TRUSTED_WINDOW_BROWSER,
            Self::Mcp => TRUSTED_WINDOW_MCP,
            Self::Telegram => TRUSTED_WINDOW_TELEGRAM,
            Self::SshKeys => TRUSTED_WINDOW_SSH_KEYS,
            Self::Audit => TRUSTED_WINDOW_AUDIT,
        }
    }

    /// The page for a path below `skin://core-trusted/` (`""` and `index.html` give the
    /// default page).
    pub fn from_page(rel_path: &str) -> Option<Self> {
        let page = rel_path.trim_start_matches('/');
        if page.is_empty() || page == "index.html" {
            return Some(Self::DEFAULT);
        }
        Self::ALL.into_iter().find(|section| section.page() == page)
    }

    /// The page a URL shows, when the URL is a compiled-in Settings page.
    pub fn from_url(url: &url::Url) -> Option<Self> {
        if url.scheme() != "skin" || url.host_str() != Some(TRUSTED_ASSET_HOST) {
            return None;
        }
        Self::from_page(url.path())
    }

    /// `skin://core-trusted/<page>`.
    pub fn url(self) -> Result<url::Url> {
        format!("skin://{TRUSTED_ASSET_HOST}/{}", self.page())
            .parse()
            .map_err(|e: url::ParseError| DesktopError::Tauri(e.to_string()))
    }

    /// The page as written in `trusted-assets/`, before Core adds the shared parts.
    fn source_html(self) -> &'static str {
        match self {
            Self::Providers => PROVIDERS_HTML,
            Self::Access => ACCESS_HTML,
            Self::Sandbox => SETTINGS_HTML,
            Self::Browser => BROWSER_HTML,
            Self::Mcp => MCP_HTML,
            Self::Telegram => TELEGRAM_HTML,
            Self::SshKeys => SSH_KEYS_HTML,
            Self::Audit => AUDIT_HTML,
        }
    }

    /// The page as the Settings window gets it: with the shared styles and the sidebar, and
    /// with this page marked as the current one in the sidebar.
    pub fn html(self) -> String {
        let link = format!("href=\"{}\"", self.page());
        let nav = SETTINGS_NAV_HTML.replacen(&link, &format!("{link} aria-current=\"page\""), 1);
        self.source_html()
            .replacen(
                SHELL_STYLE_MARKER,
                &format!("<style>\n{SETTINGS_SHELL_CSS}</style>"),
                1,
            )
            .replacen(SHELL_NAV_MARKER, &nav, 1)
    }
}

/// The label that the IPC commands of a Settings page check, for a call from `window_label`
/// whose WebView shows `page_url`.
///
/// Any window other than Settings keeps its own label. The Settings window gets the label of
/// the page it shows ([`SettingsSection::caller_label`]), so the script of one page cannot call
/// the commands of another page. When the page is unknown, the label has no rights.
pub fn settings_caller_label(window_label: &str, page_url: Option<&url::Url>) -> String {
    if window_label != TRUSTED_WINDOW_SETTINGS {
        return window_label.to_owned();
    }
    page_url
        .and_then(SettingsSection::from_url)
        .map_or(SETTINGS_UNKNOWN_PAGE_LABEL, SettingsSection::caller_label)
        .to_owned()
}

/// [`settings_caller_label`] for the window that sent an IPC command.
pub fn caller_label(window: &WebviewWindow) -> String {
    let url = window.url().ok();
    let label = settings_caller_label(window.label(), url.as_ref());
    if label == SETTINGS_UNKNOWN_PAGE_LABEL {
        tracing::warn!(
            url = url.as_ref().map(url::Url::as_str),
            "the Settings window called a page command from an unknown page; refused"
        );
    }
    label
}

/// `true` for the label of a Core-owned trusted window and for the caller label of a Settings
/// page.
pub fn is_trusted_window_label(label: &str) -> bool {
    matches!(
        label,
        TRUSTED_WINDOW_PALETTE
            | TRUSTED_WINDOW_AUDIT
            | TRUSTED_WINDOW_PROVIDERS
            | TRUSTED_WINDOW_SETTINGS
            | TRUSTED_WINDOW_SSH_KEYS
            | TRUSTED_WINDOW_ACCESS
            | TRUSTED_WINDOW_BROWSER
            | TRUSTED_WINDOW_MCP
            | TRUSTED_WINDOW_TELEGRAM
            | TRUSTED_WINDOW_BROWSER_TAKEOVER
    )
}

fn trusted_html(body: Vec<u8>) -> SkinAssetResponse {
    SkinAssetResponse {
        status: 200,
        content_type: "text/html; charset=utf-8",
        csp: TRUSTED_CORE_CSP,
        body,
    }
}

/// Serves compiled-in trusted HTML assets exclusively to matching Core window labels.
///
/// Never reads from `packages/local/` (`SEC-S3`). The Settings window gets every Settings page;
/// the palette gets only its own page.
pub fn resolve_trusted_asset(rel_path: &str, window_label: &str) -> Result<SkinAssetResponse> {
    let trimmed = rel_path.trim_start_matches('/');
    let not_found = || {
        Err(DesktopError::NotFound(format!(
            "trusted core asset `{trimmed}` not found"
        )))
    };
    match window_label {
        TRUSTED_WINDOW_PALETTE => match trimmed {
            "" | "index.html" | "palette.html" => Ok(trusted_html(PALETTE_HTML.into())),
            _ => not_found(),
        },
        TRUSTED_WINDOW_SETTINGS => match SettingsSection::from_page(trimmed) {
            Some(section) => Ok(trusted_html(section.html().into_bytes())),
            None => not_found(),
        },
        TRUSTED_WINDOW_BROWSER_TAKEOVER => match trimmed {
            "" | "index.html" | "browser-takeover.html" => {
                Ok(trusted_html(BROWSER_TAKEOVER_HTML.into()))
            }
            _ => not_found(),
        },
        _ => Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_page(section: SettingsSection) -> String {
        let asset = resolve_trusted_asset(section.page(), TRUSTED_WINDOW_SETTINGS)
            .expect("core-settings must load every Settings page");
        assert_eq!(asset.status, 200);
        String::from_utf8(asset.body).expect("utf-8")
    }

    #[test]
    fn trusted_assets_reject_main_skin_and_serve_core_windows() {
        let err = resolve_trusted_asset("palette.html", "main-skin")
            .expect_err("main-skin must not read Core window assets");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));
        // The approval window is gone: its old label loads nothing.
        let err = resolve_trusted_asset("approval.html", "core-approval")
            .expect_err("no core-approval window any more");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));

        let palette = resolve_trusted_asset("palette.html", TRUSTED_WINDOW_PALETTE)
            .expect("core-palette must load embedded palette.html");
        assert_eq!(palette.status, 200);
        assert!(String::from_utf8_lossy(&palette.body).contains("Command Palette"));

        // Only the Settings window loads a Settings page. The palette loads only its own page,
        // and no other label loads anything.
        for section in SettingsSection::ALL {
            let err = resolve_trusted_asset(section.page(), TRUSTED_WINDOW_PALETTE)
                .expect_err("each trusted window only loads its own page");
            assert!(matches!(err, DesktopError::NotFound(_)));
            for label in [
                "main-skin",
                "evil",
                TRUSTED_WINDOW_AUDIT,
                TRUSTED_WINDOW_PROVIDERS,
                TRUSTED_WINDOW_SSH_KEYS,
                TRUSTED_WINDOW_ACCESS,
                SETTINGS_UNKNOWN_PAGE_LABEL,
            ] {
                let err = resolve_trusted_asset(section.page(), label)
                    .expect_err("no window with this label may load a Settings page");
                assert!(
                    matches!(err, DesktopError::UntrustedWindowCaller { .. }),
                    "{label}"
                );
            }
        }
        for page in [
            "approval.html",
            "palette.html",
            "nope.html",
            "settings-nav.html",
        ] {
            let err = resolve_trusted_asset(page, TRUSTED_WINDOW_SETTINGS)
                .expect_err("the Settings window loads only Settings pages");
            assert!(matches!(err, DesktopError::NotFound(_)), "{page}");
        }

        let audit_html = settings_page(SettingsSection::Audit);
        assert!(audit_html.contains("audit_log_query"));

        let providers_html = settings_page(SettingsSection::Providers);
        assert!(providers_html.contains("providers_status"));
        assert!(providers_html.contains("providers_begin_sign_in"));

        let settings_html = settings_page(SettingsSection::Sandbox);
        assert!(settings_html.contains("sandbox_settings_get"));

        let ssh_keys_html = settings_page(SettingsSection::SshKeys);
        for command in ["ssh_keys_list", "ssh_keys_generate", "ssh_keys_delete"] {
            assert!(ssh_keys_html.contains(command), "{command}");
        }

        let access_html = settings_page(SettingsSection::Access);
        for command in [
            "access_view",
            "access_resolve",
            "access_grant_add",
            "access_grant_revoke",
            "security_settings_get",
            "security_settings_set",
            "github_tokens_list",
            "github_token_set",
            "github_token_delete",
        ] {
            assert!(access_html.contains(command), "{command}");
        }
        // The Bot's reason is untrusted text. The page never builds HTML from data.
        assert!(!access_html.contains("innerHTML"));

        let browser_html = settings_page(SettingsSection::Browser);
        for command in [
            "browser_settings_view",
            "browser_runtime_install",
            "browser_settings_save",
            "browser_profile_delete",
            "browser_provider_connect_1password",
            "browser_provider_disconnect",
            "browser_provider_sync",
            "browser_secret_upsert",
            "browser_secret_reveal",
            "browser_secret_delete",
        ] {
            assert!(browser_html.contains(command), "{command}");
        }
        assert!(!browser_html.contains("innerHTML"));

        let mcp_html = settings_page(SettingsSection::Mcp);
        for command in [
            "mcp_settings_view",
            "mcp_server_upsert",
            "mcp_server_delete",
            "mcp_server_set_enabled",
            "mcp_server_set_auth",
            "mcp_server_revoke_auth",
            "mcp_server_start_oauth",
            "mcp_server_inspect_actions",
            "mcp_request_resolve",
            "mcp_request_start_oauth",
        ] {
            assert!(mcp_html.contains(command), "{command}");
        }
        assert!(!mcp_html.contains("innerHTML"));

        let telegram_html = settings_page(SettingsSection::Telegram);
        for command in [
            "telegram_settings_view",
            "telegram_set_enabled",
            "telegram_bot_connect",
            "telegram_bot_disconnect",
            "telegram_bot_set_enabled",
            "telegram_project_link_group",
            "telegram_project_unlink_group",
            "telegram_project_set_options",
            "telegram_start_group_link",
            "telegram_start_user_pair",
            "telegram_open_url",
            "telegram_export_project_invite",
            "telegram_user_upsert",
            "telegram_user_delete",
            "telegram_user_set_project_access",
            "telegram_user_set_bot_access",
            "telegram_approve_seen_user",
        ] {
            assert!(telegram_html.contains(command), "{command}");
        }
        assert!(!telegram_html.contains("innerHTML"));

        let takeover =
            resolve_trusted_asset("browser-takeover.html", TRUSTED_WINDOW_BROWSER_TAKEOVER)
                .expect("core-browser-takeover must load browser-takeover.html");
        assert_eq!(takeover.status, 200);
        let takeover_html = String::from_utf8(takeover.body).expect("utf-8");
        for command in [
            "browser_takeover_state",
            "browser_takeover_input",
            "browser_takeover_finish",
        ] {
            assert!(takeover_html.contains(command), "{command}");
        }
        assert!(!takeover_html.contains("innerHTML"));
        assert!(matches!(
            resolve_trusted_asset("browser-takeover.html", "main-skin"),
            Err(DesktopError::UntrustedWindowCaller { .. })
        ));
        assert!(matches!(
            resolve_trusted_asset("browser-takeover.html", TRUSTED_WINDOW_SETTINGS),
            Err(DesktopError::NotFound(_))
        ));
    }

    #[test]
    fn every_settings_page_gets_the_shared_styles_and_the_sidebar() {
        for section in SettingsSection::ALL {
            let source = section.source_html();
            assert_eq!(source.matches(SHELL_STYLE_MARKER).count(), 1, "{section:?}");
            assert_eq!(source.matches(SHELL_NAV_MARKER).count(), 1, "{section:?}");

            let html = settings_page(section);
            assert!(!html.contains(SHELL_STYLE_MARKER) && !html.contains(SHELL_NAV_MARKER));
            assert!(html.contains("class=\"settings-nav\""), "{section:?}");
            // The sidebar links to every page and marks only the page it is on.
            for other in SettingsSection::ALL {
                assert!(
                    html.contains(&format!("href=\"{}\"", other.page())),
                    "{other:?}"
                );
            }
            let marked = html.matches(".html\" aria-current=\"page\">").count();
            assert_eq!(marked, 1, "{section:?}");
            assert!(html.contains(&format!(
                "href=\"{}\" aria-current=\"page\"",
                section.page()
            )));
            // Offline-only: no external scripts, styles, or fetches. No HTML built from data.
            assert!(
                !html.contains("http://") && !html.contains("https://"),
                "{section:?}"
            );
            assert!(!html.contains("<script src"), "{section:?}");
        }
        assert!(!SETTINGS_NAV_HTML.contains("innerHTML"));
        assert_eq!(
            SettingsSection::from_page(""),
            Some(SettingsSection::DEFAULT)
        );
        assert_eq!(
            SettingsSection::from_page("/index.html"),
            Some(SettingsSection::DEFAULT)
        );
        assert_eq!(SettingsSection::from_page("approval.html"), None);
    }

    #[test]
    fn a_settings_page_has_only_its_own_caller_label() {
        let url = |s: &str| s.parse::<url::Url>().expect("url");
        for section in SettingsSection::ALL {
            let page = section.url().expect("page url");
            assert_eq!(SettingsSection::from_url(&page), Some(section));
            assert_eq!(
                settings_caller_label(TRUSTED_WINDOW_SETTINGS, Some(&page)),
                section.caller_label()
            );
            // A query or a fragment does not change the page.
            let with_query = url(&format!("{page}?x=1#top"));
            assert_eq!(SettingsSection::from_url(&with_query), Some(section));
            // Another window that shows the same URL gets no rights from it.
            for label in ["main-skin", TRUSTED_WINDOW_PALETTE, "evil"] {
                assert_eq!(settings_caller_label(label, Some(&page)), label);
            }
        }
        // Each page has its own label.
        let mut labels: Vec<_> = SettingsSection::ALL
            .iter()
            .map(|section| section.caller_label())
            .collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), SettingsSection::ALL.len());

        // The Settings window on anything else has no rights.
        for other in [
            "skin://active/access.html",
            "skin://sdk/access.html",
            "skin://core-trusted/approval.html",
            "skin://core-trusted/sub/access.html",
            "https://core-trusted/access.html",
            "core-approval://core-trusted/access.html",
        ] {
            let label = settings_caller_label(TRUSTED_WINDOW_SETTINGS, Some(&url(other)));
            assert_eq!(label, SETTINGS_UNKNOWN_PAGE_LABEL, "{other}");
        }
        assert_eq!(
            settings_caller_label(TRUSTED_WINDOW_SETTINGS, None),
            SETTINGS_UNKNOWN_PAGE_LABEL
        );
        assert!(!is_trusted_window_label(SETTINGS_UNKNOWN_PAGE_LABEL));
    }
}
