//! Custom `skin://` asset protocol resolver with strict CSP, MIME types, and traversal guards (`T6.1`, `NFR-S1`).

use crate::error::{DesktopError, Result};
use crate::trusted_ui::{
    resolve_trusted_asset, TRUSTED_WINDOW_APPROVAL, TRUSTED_WINDOW_AUDIT, TRUSTED_WINDOW_PALETTE,
    TRUSTED_WINDOW_SETTINGS,
};
use http::{header, Response, StatusCode};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Strict Content-Security-Policy injected into every `skin://` response.
pub const SKIN_CSP: &str = "default-src 'self' skin: data: blob:; script-src 'self' 'unsafe-inline' skin: blob:; style-src 'self' 'unsafe-inline' skin:; img-src 'self' skin: data: blob:; font-src 'self' skin: data:; connect-src 'self' skin: ipc: http://ipc.localhost https://ipc.localhost; object-src 'none'";

/// Content-Security-Policy for compiled-in Core trusted windows (`core-approval`, `core-palette`, `core-audit`).
pub const TRUSTED_CORE_CSP: &str = "default-src 'self' skin: core-approval: data: blob:; script-src 'self' 'unsafe-inline' skin:; style-src 'self' 'unsafe-inline' skin:; connect-src 'self' skin: core-approval: ipc: http://ipc.localhost https://ipc.localhost; object-src 'none'";

/// Resolved HTTP response payload produced by [`resolve_skin_uri`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinAssetResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub csp: &'static str,
    pub body: Vec<u8>,
}

impl SkinAssetResponse {
    /// Converts this resolved asset into a standard `http::Response<Vec<u8>>` with security and CORS headers.
    pub fn into_http_response(self) -> Response<Vec<u8>> {
        Response::builder()
            .status(StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
            .header(header::CONTENT_TYPE, self.content_type)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, OPTIONS")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "*")
            .header("Content-Security-Policy", self.csp)
            .header("X-Content-Type-Options", "nosniff")
            .header(header::CACHE_CONTROL, "no-store")
            .body(self.body)
            .unwrap_or_else(|_| Response::new(Vec::new()))
    }
}

/// Converts a [`DesktopError`] from protocol resolution into an HTTP error response (`403` / `404` / `400`).
pub fn error_to_http_response(err: &DesktopError) -> Response<Vec<u8>> {
    let status = match err {
        DesktopError::ForbiddenPath(_) | DesktopError::UntrustedWindowCaller { .. } => {
            StatusCode::FORBIDDEN
        }
        DesktopError::NotFound(_) => StatusCode::NOT_FOUND,
        DesktopError::InvalidArgument(_) => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header("Content-Security-Policy", SKIN_CSP)
        .header("X-Content-Type-Options", "nosniff")
        .body(err.to_string().into_bytes())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

/// Maps file extensions to accurate MIME types for WebView ES modules, styles, WASM, and images.
pub fn mime_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Pure resolver for `skin://sdk/<rel>`, `skin://active/<rel>`, and `http://skin.localhost/{sdk,active}/<rel>`.
///
/// Enforces path-traversal (`..`, null bytes, backslashes) and symlink-escape blocking (`403 Forbidden`),
/// injects [`SKIN_CSP`], and falls back to minimal embedded SDK stubs if `sdk_dist_dir` has not been built yet.
pub fn resolve_skin_uri(
    uri: &str,
    active_skin_dir: &Path,
    sdk_dist_dir: &Path,
) -> Result<SkinAssetResponse> {
    let (namespace, raw_rel) = parse_skin_namespace_and_rel(uri)?;

    match namespace.as_str() {
        "sdk" => {
            let default_file = if raw_rel.is_empty() {
                "index.js"
            } else {
                raw_rel.as_str()
            };
            let clean_rel = validate_relative_asset_path(default_file)?;
            if sdk_dist_dir.is_dir() {
                let candidate = resolve_contained_file(sdk_dist_dir, &clean_rel)?;
                if let Some(bytes) = read_if_file(&candidate)? {
                    return Ok(SkinAssetResponse {
                        status: 200,
                        content_type: mime_type_for_path(&candidate),
                        csp: SKIN_CSP,
                        body: bytes,
                    });
                }
            }
            if let Some((mime, stub_bytes)) = embedded_sdk_fallback(&clean_rel) {
                return Ok(SkinAssetResponse {
                    status: 200,
                    content_type: mime,
                    csp: SKIN_CSP,
                    body: stub_bytes.to_vec(),
                });
            }
            Err(DesktopError::NotFound(format!(
                "sdk asset `{}` not found",
                clean_rel.display()
            )))
        }
        "active" => {
            let default_file = if raw_rel.is_empty() {
                "index.html"
            } else {
                raw_rel.as_str()
            };
            let clean_rel = validate_relative_asset_path(default_file)?;
            if !active_skin_dir.is_dir() {
                return Err(DesktopError::NotFound(format!(
                    "active skin directory `{}` does not exist",
                    active_skin_dir.display()
                )));
            }
            let target = resolve_contained_file(active_skin_dir, &clean_rel)?;
            let bytes = read_if_file(&target)?.ok_or_else(|| {
                DesktopError::NotFound(format!("skin asset `{}` not found", clean_rel.display()))
            })?;
            Ok(SkinAssetResponse {
                status: 200,
                content_type: mime_type_for_path(&target),
                csp: SKIN_CSP,
                body: bytes,
            })
        }
        other => Err(DesktopError::NotFound(format!(
            "unknown skin protocol namespace `{other}`"
        ))),
    }
}

/// Full request router used by Tauri's `skin://` URI scheme handler, adding trusted Core UI
/// enforcement (`core-approval`, `core-palette`, `core-audit`) on `skin://core-trusted/...`.
pub fn resolve_skin_request_for_window(
    uri: &str,
    window_label: &str,
    active_skin_dir: &Path,
    sdk_dist_dir: &Path,
) -> Result<SkinAssetResponse> {
    let (namespace, raw_rel) = parse_skin_namespace_and_rel(uri)?;
    if namespace == "core-trusted" {
        let is_trusted_label = matches!(
            window_label,
            TRUSTED_WINDOW_APPROVAL
                | TRUSTED_WINDOW_PALETTE
                | TRUSTED_WINDOW_AUDIT
                | TRUSTED_WINDOW_SETTINGS
        );
        if !is_trusted_label {
            return Err(DesktopError::UntrustedWindowCaller {
                label: window_label.to_owned(),
            });
        }
        return resolve_trusted_asset(&raw_rel, window_label);
    }
    resolve_skin_uri(uri, active_skin_dir, sdk_dist_dir)
}

fn parse_skin_namespace_and_rel(uri: &str) -> Result<(String, String)> {
    // Reject traversal/dot-segments/null-bytes on the raw URI BEFORE `Url::parse` normalizes `..` away!
    let without_query = uri.split(['?', '#']).next().unwrap_or(uri);
    if let Some(after_scheme) = without_query.split_once("://").map(|(_, rest)| rest) {
        let decoded_raw = percent_decode(after_scheme)?;
        if decoded_raw.contains('\0')
            || decoded_raw.contains('\\')
            || after_scheme.contains('\\')
            || decoded_raw.split('/').any(|seg| seg == "..")
        {
            return Err(DesktopError::ForbiddenPath(uri.to_owned()));
        }
    }

    let parsed = url::Url::parse(uri)
        .map_err(|e| DesktopError::InvalidArgument(format!("invalid skin URI `{uri}`: {e}")))?;

    let (namespace, raw_path) = match parsed.scheme() {
        "skin" => {
            let host = parsed.host_str().unwrap_or_default().to_owned();
            let path = parsed.path().trim_start_matches('/').to_owned();
            if host.is_empty() {
                return Err(DesktopError::InvalidArgument(format!(
                    "missing namespace host in `{uri}`"
                )));
            }
            if host == "localhost" {
                let mut parts = path.splitn(2, '/');
                let ns = parts.next().unwrap_or_default().to_owned();
                let rel = parts.next().unwrap_or_default().to_owned();
                if ns.is_empty() {
                    return Err(DesktopError::InvalidArgument(format!(
                        "missing namespace segment in `{uri}`"
                    )));
                }
                (ns, rel)
            } else {
                (host, path)
            }
        }
        "http" | "https" if parsed.host_str() == Some("skin.localhost") => {
            let trimmed = parsed.path().trim_start_matches('/');
            let mut parts = trimmed.splitn(2, '/');
            let ns = parts.next().unwrap_or_default().to_owned();
            let rel = parts.next().unwrap_or_default().to_owned();
            if ns.is_empty() {
                return Err(DesktopError::InvalidArgument(format!(
                    "missing namespace segment in `{uri}`"
                )));
            }
            (ns, rel)
        }
        other => {
            return Err(DesktopError::InvalidArgument(format!(
                "unsupported URI scheme `{other}`"
            )));
        }
    };

    Ok((namespace, raw_path))
}

/// Validates and normalizes a relative asset path, blocking traversal (`..`), null bytes,
/// backslashes, and percent-encoded escapes (`%2e%2e`, `%00`, `%5c`).
pub fn validate_relative_asset_path(raw_rel: &str) -> Result<PathBuf> {
    let decoded = percent_decode(raw_rel)?;
    if decoded.contains('\0') || decoded.contains('\\') || raw_rel.contains('\\') {
        return Err(DesktopError::ForbiddenPath(raw_rel.to_owned()));
    }

    let trimmed = decoded.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err(DesktopError::ForbiddenPath("empty asset path".to_owned()));
    }

    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let seg_str = seg.to_string_lossy();
                if seg_str == ".." || seg_str.contains('\0') {
                    return Err(DesktopError::ForbiddenPath(raw_rel.to_owned()));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DesktopError::ForbiddenPath(raw_rel.to_owned()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(DesktopError::ForbiddenPath(raw_rel.to_owned()));
    }
    Ok(clean)
}

fn resolve_contained_file(root: &Path, clean_rel: &Path) -> Result<PathBuf> {
    let canon_root = fs::canonicalize(root)?;
    let joined = root.join(clean_rel);

    // Check symlink escape even if target does not exist or points outside `root`.
    if let Ok(meta) = fs::symlink_metadata(&joined) {
        if meta.file_type().is_symlink() {
            let canon_target = fs::canonicalize(&joined).map_err(|_| {
                DesktopError::ForbiddenPath(format!(
                    "dangling or escaping symlink `{}`",
                    clean_rel.display()
                ))
            })?;
            if !canon_target.starts_with(&canon_root) {
                return Err(DesktopError::ForbiddenPath(format!(
                    "symlink escapes package root: `{}`",
                    clean_rel.display()
                )));
            }
            return Ok(canon_target);
        }
    }

    if joined.exists() {
        let canon_target = fs::canonicalize(&joined)?;
        if !canon_target.starts_with(&canon_root) {
            return Err(DesktopError::ForbiddenPath(format!(
                "path escapes package root: `{}`",
                clean_rel.display()
            )));
        }
        return Ok(canon_target);
    }

    // Check intermediate path components for symlinks pointing outside root.
    let mut probe = root.to_path_buf();
    for comp in clean_rel.components() {
        probe.push(comp);
        if probe.exists() {
            let canon_probe = fs::canonicalize(&probe)?;
            if !canon_probe.starts_with(&canon_root) {
                return Err(DesktopError::ForbiddenPath(format!(
                    "ancestor symlink escapes root: `{}`",
                    clean_rel.display()
                )));
            }
        }
    }

    Ok(joined)
}

fn read_if_file(path: &Path) -> Result<Option<Vec<u8>>> {
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(fs::read(path)?))
}

fn percent_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(DesktopError::ForbiddenPath(input.to_owned()));
            }
            let hex_str = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| DesktopError::ForbiddenPath(input.to_owned()))?;
            let val = u8::from_str_radix(hex_str, 16)
                .map_err(|_| DesktopError::ForbiddenPath(input.to_owned()))?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| DesktopError::ForbiddenPath(input.to_owned()))
}

fn embedded_sdk_fallback(clean_rel: &Path) -> Option<(&'static str, &'static [u8])> {
    let rel_str = clean_rel.to_string_lossy();
    match rel_str.as_ref() {
        "index.js" | "index.mjs" => Some((
            "application/javascript; charset=utf-8",
            b"// Bot Swarm Skin SDK fallback stub (run `npm run build` in packages/skin-sdk)\nexport const SDK_FALLBACK_STUB = true;\n",
        )),
        "theme.css" => Some((
            "text/css; charset=utf-8",
            b":root { --bs-bg: #0f1117; --bs-surface: #181b24; --bs-text: #eef1f7; --bs-accent: #4f8cff; }\n",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[test]
    fn resolves_active_and_sdk_with_csp_and_mime_and_blocks_traversal() -> Result<()> {
        let tmp = TempDir::new()?;
        let active_dir = tmp.path().join("active-skin");
        let sdk_dir = tmp.path().join("sdk-dist");
        fs::create_dir_all(&active_dir)?;
        fs::create_dir_all(&sdk_dir)?;

        fs::write(
            active_dir.join("index.html"),
            "<html><body>Skin</body></html>",
        )?;
        fs::write(active_dir.join("app.mjs"), "export const x = 1;")?;
        fs::write(active_dir.join("logo.svg"), "<svg></svg>")?;
        fs::write(sdk_dir.join("index.js"), "export class WorldStore {}")?;

        let html_resp = resolve_skin_uri("skin://active/index.html", &active_dir, &sdk_dir)?;
        assert_eq!(html_resp.status, 200);
        assert_eq!(html_resp.content_type, "text/html; charset=utf-8");
        assert!(html_resp.csp.contains("object-src 'none'"));
        assert!(html_resp
            .csp
            .contains("connect-src 'self' skin: ipc: http://ipc.localhost"));
        assert_eq!(html_resp.body, b"<html><body>Skin</body></html>");

        let sdk_resp = resolve_skin_uri("skin://sdk/index.js", &active_dir, &sdk_dir)?;
        assert_eq!(sdk_resp.status, 200);
        assert_eq!(
            sdk_resp.content_type,
            "application/javascript; charset=utf-8"
        );
        assert_eq!(sdk_resp.body, b"export class WorldStore {}");

        // http://skin.localhost alias + MIME types
        let mjs_resp = resolve_skin_uri(
            "http://skin.localhost/active/app.mjs",
            &active_dir,
            &sdk_dir,
        )?;
        assert_eq!(
            mjs_resp.content_type,
            "application/javascript; charset=utf-8"
        );
        let svg_resp = resolve_skin_uri("skin://active/logo.svg", &active_dir, &sdk_dir)?;
        assert_eq!(svg_resp.content_type, "image/svg+xml");

        // Traversal attempts -> 403 ForbiddenPath
        for attack in [
            "skin://active/../../etc/passwd",
            "skin://active/%2e%2e/%2e%2e/etc/passwd",
            "skin://sdk/../../etc/passwd",
            "skin://active/foo%00bar.html",
            "skin://active/..\\..\\secret.txt",
        ] {
            let err = resolve_skin_uri(attack, &active_dir, &sdk_dir)
                .expect_err("traversal must be blocked");
            assert!(
                matches!(err, DesktopError::ForbiddenPath(_)),
                "expected ForbiddenPath for {attack}, got {err:?}"
            );
            let http_resp = error_to_http_response(&err);
            assert_eq!(http_resp.status(), StatusCode::FORBIDDEN);
        }

        // Symlink escape outside root -> 403 ForbiddenPath
        let outside_secret = tmp.path().join("outside-secret.txt");
        fs::write(&outside_secret, "TOP_SECRET")?;
        symlink(&outside_secret, active_dir.join("escape.txt"))?;
        let sym_err = resolve_skin_uri("skin://active/escape.txt", &active_dir, &sdk_dir)
            .expect_err("symlink escape must be blocked");
        assert!(matches!(sym_err, DesktopError::ForbiddenPath(_)));
        assert_eq!(
            error_to_http_response(&sym_err).status(),
            StatusCode::FORBIDDEN
        );

        // Missing sdk_dist_dir still serves embedded fallback stub
        let missing_sdk = tmp.path().join("does-not-exist");
        let stub = resolve_skin_uri("skin://sdk/index.js", &active_dir, &missing_sdk)?;
        assert_eq!(stub.status, 200);
        assert!(String::from_utf8_lossy(&stub.body).contains("SDK_FALLBACK_STUB"));

        Ok(())
    }
}
