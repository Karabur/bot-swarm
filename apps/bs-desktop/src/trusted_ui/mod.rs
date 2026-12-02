//! Unspoofable Core-owned trusted UI windows (`core-approval`, `core-palette`, TouchID) (`T6.4`).

pub mod access_window;
pub mod approval_window;
pub mod palette_window;
pub mod providers_window;
pub mod settings_window;
pub mod ssh_keys_window;
pub mod touchid_macos;

use crate::error::{DesktopError, Result};
use crate::skin_protocol::{SkinAssetResponse, TRUSTED_CORE_CSP};

/// Trusted window label for deterministic `SEC-U1` / `SEC-S3` approval resolution.
pub const TRUSTED_WINDOW_APPROVAL: &str = "core-approval";
/// Trusted window label for the Core `Cmd+K` / `Cmd+Shift+Space` Command Palette.
pub const TRUSTED_WINDOW_PALETTE: &str = "core-palette";
/// Trusted window label for the Core Audit Log viewer.
pub const TRUSTED_WINDOW_AUDIT: &str = "core-audit";
/// Trusted window label for Core Settings (sandbox deny list, CLI run mode).
pub const TRUSTED_WINDOW_SETTINGS: &str = "core-settings";

/// Trusted window label for the Core Providers & Sign-in window.
pub const TRUSTED_WINDOW_PROVIDERS: &str = "core-providers";

/// Trusted window label for the Core SSH Keys window.
pub const TRUSTED_WINDOW_SSH_KEYS: &str = "core-ssh-keys";

/// Trusted window label for the Core Access & Security window.
pub const TRUSTED_WINDOW_ACCESS: &str = "core-access";

/// Compiled-in approval UI HTML (never overridable by `packages/local/`).
pub const APPROVAL_HTML: &str = include_str!("../../trusted-assets/approval.html");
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

/// `true` for every Core-owned trusted window label.
pub fn is_trusted_window_label(label: &str) -> bool {
    matches!(
        label,
        TRUSTED_WINDOW_APPROVAL
            | TRUSTED_WINDOW_PALETTE
            | TRUSTED_WINDOW_AUDIT
            | TRUSTED_WINDOW_PROVIDERS
            | TRUSTED_WINDOW_SETTINGS
            | TRUSTED_WINDOW_SSH_KEYS
            | TRUSTED_WINDOW_ACCESS
    )
}

/// Serves compiled-in trusted HTML assets exclusively to matching Core window labels.
///
/// Never reads from `packages/local/` (`SEC-S3`).
pub fn resolve_trusted_asset(rel_path: &str, window_label: &str) -> Result<SkinAssetResponse> {
    let trimmed = rel_path.trim_start_matches('/');
    match (window_label, trimmed) {
        (TRUSTED_WINDOW_APPROVAL, "" | "index.html" | "approval.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: APPROVAL_HTML.as_bytes().to_vec(),
        }),
        (TRUSTED_WINDOW_PALETTE, "" | "index.html" | "palette.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: PALETTE_HTML.as_bytes().to_vec(),
        }),
        (TRUSTED_WINDOW_AUDIT, "" | "index.html" | "audit.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: AUDIT_HTML.as_bytes().to_vec(),
        }),
        (TRUSTED_WINDOW_PROVIDERS, "" | "index.html" | "providers.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: PROVIDERS_HTML.as_bytes().to_vec(),
        }),
        (TRUSTED_WINDOW_SETTINGS, "" | "index.html" | "settings.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: SETTINGS_HTML.as_bytes().to_vec(),
        }),
        (TRUSTED_WINDOW_SSH_KEYS, "" | "index.html" | "ssh-keys.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: SSH_KEYS_HTML.as_bytes().to_vec(),
        }),
        (TRUSTED_WINDOW_ACCESS, "" | "index.html" | "access.html") => Ok(SkinAssetResponse {
            status: 200,
            content_type: "text/html; charset=utf-8",
            csp: TRUSTED_CORE_CSP,
            body: ACCESS_HTML.as_bytes().to_vec(),
        }),
        (
            TRUSTED_WINDOW_APPROVAL
            | TRUSTED_WINDOW_PALETTE
            | TRUSTED_WINDOW_AUDIT
            | TRUSTED_WINDOW_PROVIDERS
            | TRUSTED_WINDOW_SETTINGS
            | TRUSTED_WINDOW_SSH_KEYS
            | TRUSTED_WINDOW_ACCESS,
            other,
        ) => Err(DesktopError::NotFound(format!(
            "trusted core asset `{other}` not found"
        ))),
        _ => Err(DesktopError::UntrustedWindowCaller {
            label: window_label.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_assets_reject_main_skin_and_serve_core_windows() {
        let err = resolve_trusted_asset("approval.html", "main-skin")
            .expect_err("main-skin must not read core-approval assets");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));

        let approval = resolve_trusted_asset("approval.html", TRUSTED_WINDOW_APPROVAL)
            .expect("core-approval must load embedded approval.html");
        assert_eq!(approval.status, 200);
        assert!(String::from_utf8_lossy(&approval.body).contains("Core Security Approval Queue"));

        let palette = resolve_trusted_asset("palette.html", TRUSTED_WINDOW_PALETTE)
            .expect("core-palette must load embedded palette.html");
        assert_eq!(palette.status, 200);
        assert!(String::from_utf8_lossy(&palette.body).contains("Command Palette"));

        let audit = resolve_trusted_asset("audit.html", TRUSTED_WINDOW_AUDIT)
            .expect("core-audit must load embedded audit.html");
        assert_eq!(audit.status, 200);
        let audit_html = String::from_utf8_lossy(&audit.body);
        assert!(audit_html.contains("audit_log_query"));
        // Offline-only: no external scripts, styles, or fetches.
        assert!(!audit_html.contains("http://") && !audit_html.contains("https://"));
        let err = resolve_trusted_asset("audit.html", "main-skin")
            .expect_err("main-skin must not read the audit viewer");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));

        let providers = resolve_trusted_asset("providers.html", TRUSTED_WINDOW_PROVIDERS)
            .expect("core-providers must load embedded providers.html");
        let providers_html = String::from_utf8_lossy(&providers.body);
        assert!(providers_html.contains("providers_status"));
        assert!(providers_html.contains("providers_begin_sign_in"));
        assert!(!providers_html.contains("http://") && !providers_html.contains("<script src"));
        let err = resolve_trusted_asset("providers.html", "main-skin")
            .expect_err("main-skin must not load the providers window");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));
        let err = resolve_trusted_asset("providers.html", TRUSTED_WINDOW_AUDIT)
            .expect_err("each trusted window only loads its own page");
        assert!(matches!(err, DesktopError::NotFound(_)));
        let settings = resolve_trusted_asset("settings.html", TRUSTED_WINDOW_SETTINGS)
            .expect("core-settings must load embedded settings.html");
        let settings_html = String::from_utf8_lossy(&settings.body);
        assert!(settings_html.contains("sandbox_settings_get"));
        assert!(!settings_html.contains("http://") && !settings_html.contains("https://"));
        for label in ["main-skin", TRUSTED_WINDOW_AUDIT, TRUSTED_WINDOW_APPROVAL] {
            assert!(resolve_trusted_asset("settings.html", label)
                .map(|a| a.body != settings.body)
                .unwrap_or(true));
        }

        let ssh_keys = resolve_trusted_asset("ssh-keys.html", TRUSTED_WINDOW_SSH_KEYS)
            .expect("core-ssh-keys must load embedded ssh-keys.html");
        let ssh_keys_html = String::from_utf8_lossy(&ssh_keys.body);
        for command in ["ssh_keys_list", "ssh_keys_generate", "ssh_keys_delete"] {
            assert!(ssh_keys_html.contains(command), "{command}");
        }
        assert!(!ssh_keys_html.contains("http://") && !ssh_keys_html.contains("https://"));
        assert!(!ssh_keys_html.contains("<script src"));
        let err = resolve_trusted_asset("ssh-keys.html", "main-skin")
            .expect_err("main-skin must not load the SSH Keys window");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));
        let err = resolve_trusted_asset("ssh-keys.html", TRUSTED_WINDOW_SETTINGS)
            .expect_err("each trusted window only loads its own page");
        assert!(matches!(err, DesktopError::NotFound(_)));

        let access = resolve_trusted_asset("access.html", TRUSTED_WINDOW_ACCESS)
            .expect("core-access must load embedded access.html");
        let access_html = String::from_utf8_lossy(&access.body);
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
        assert!(!access_html.contains("http://") && !access_html.contains("https://"));
        assert!(!access_html.contains("<script src"));
        // The Bot's reason is untrusted text. The page never builds HTML from data.
        assert!(!access_html.contains("innerHTML"));
        let err = resolve_trusted_asset("access.html", "main-skin")
            .expect_err("main-skin must not load the Access & Security window");
        assert!(matches!(err, DesktopError::UntrustedWindowCaller { .. }));
        let err = resolve_trusted_asset("access.html", TRUSTED_WINDOW_SSH_KEYS)
            .expect_err("each trusted window only loads its own page");
        assert!(matches!(err, DesktopError::NotFound(_)));

        let approval_html = String::from_utf8_lossy(&approval.body);
        assert!(approval_html.contains("config_trust_list_pending"));
        assert!(approval_html.contains("config_trust_resolve"));
    }
}
