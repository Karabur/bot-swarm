//! Tolerant parsing of interactive CLI login output (ANSI stripping, URL / code / token
//! extraction) and redaction of credentials before any text leaves a login flow.

use regex::Regex;
use std::sync::OnceLock;

/// Compiles `pattern` once. All patterns here are literals; `None` only if one were invalid,
/// in which case the matcher simply finds nothing.
fn cached(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn ansi_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    // CSI sequences, OSC sequences (BEL or ST terminated), and two-byte escapes.
    cached(
        &RE,
        r"\x1b\[[0-9;?<>=!]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()][0-9A-Za-z]|\x1b[@-Z\\-_]",
    )
}

fn url_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&RE, r#"https://[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=%]+"#)
}

fn claude_token_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&RE, r"sk-ant-oat[0-9A-Za-z_\-]{16,}")
}

fn device_code_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    cached(&RE, r"\b[A-Z0-9]{4,5}-[A-Z0-9]{4,5}\b")
}

fn email_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    cached(
        &RE,
        r"[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)+",
    )
}

fn secret_like_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    cached(
        &RE,
        r"sk-ant-[0-9A-Za-z_\-]{8,}|sk-[0-9A-Za-z_\-]{20,}|xai-[0-9A-Za-z_\-]{20,}|AIza[0-9A-Za-z_\-]{20,}|ya29\.[0-9A-Za-z_\-.]{20,}|1//[0-9A-Za-z_\-]{20,}",
    )
}

/// Removes terminal escape sequences and carriage returns so prompts and URLs can be matched.
pub(crate) fn strip_ansi(raw: &str) -> String {
    // Colour/style (SGR) sequences vanish; cursor movement and erase sequences become a line
    // break so text a TUI redraws in place never glues onto a URL or token.
    let no_escapes = match ansi_re() {
        Some(re) => re.replace_all(raw, |caps: &regex::Captures<'_>| {
            let seq = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            if seq.starts_with("\x1b[") && seq.ends_with('m') {
                ""
            } else {
                "\n"
            }
        }),
        None => std::borrow::Cow::Borrowed(raw),
    };
    no_escapes
        .chars()
        .map(|c| if c == '\r' { '\n' } else { c })
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect()
}

/// Finds the first complete `https://` URL in `text[from..]` whose host matches one of
/// `hosts` (any host when empty). A URL that touches the end of `text` may still be arriving,
/// so it is only accepted when `complete` (the process exited).
pub(crate) fn find_url(text: &str, from: usize, hosts: &[&str], complete: bool) -> Option<String> {
    let start = from.min(text.len());
    let slice = text.get(start..)?;
    url_re()?.find_iter(slice).find_map(|m| {
        if m.end() == slice.len() && !complete {
            return None;
        }
        let url = m.as_str().trim_end_matches(['.', ',', ')', '\'', '"']);
        let host = url
            .strip_prefix("https://")
            .and_then(|rest| rest.split(['/', '?', '#', ':']).next())
            .unwrap_or_default();
        let host_ok = hosts.is_empty() || hosts.iter().any(|h| host.ends_with(h));
        host_ok.then(|| url.to_owned())
    })
}

/// Finds a complete Claude long-lived OAuth token (`sk-ant-oat…`) in `text`.
pub(crate) fn find_claude_token(text: &str, complete: bool) -> Option<String> {
    claude_token_re()?.find_iter(text).find_map(|m| {
        if m.end() == text.len() && !complete {
            return None;
        }
        Some(m.as_str().to_owned())
    })
}

/// Finds a device code such as `ABCD-1234` in `text[from..]`.
pub(crate) fn find_device_code(text: &str, from: usize) -> Option<String> {
    let slice = text.get(from.min(text.len())..)?;
    device_code_re()?.find(slice).map(|m| m.as_str().to_owned())
}

/// Finds an e-mail address (the signed-in account) in `text[from..]`.
pub(crate) fn find_email(text: &str, from: usize) -> Option<String> {
    let slice = text.get(from.min(text.len())..)?;
    email_re()?.find(slice).map(|m| m.as_str().to_owned())
}

/// Case-insensitive search for any of `needles` in `text[from..]`; returns the byte offset just
/// past the earliest match.
pub(crate) fn find_any_ci(text: &str, from: usize, needles: &[&str]) -> Option<usize> {
    let start = from.min(text.len());
    let haystack = text.get(start..)?.to_ascii_lowercase();
    needles
        .iter()
        .filter_map(|n| {
            let needle = n.to_ascii_lowercase();
            haystack.find(&needle).map(|i| start + i + needle.len())
        })
        .min()
}

/// Redacts credential-shaped strings and every value in `extra` from `text`.
pub(crate) fn redact(text: &str, extra: &[String]) -> String {
    let mut out = match secret_like_re() {
        Some(re) => re.replace_all(text, "<REDACTED>").into_owned(),
        // Fail safe: without the pattern, never echo the text.
        None => return "<output hidden>".to_owned(),
    };
    for value in extra {
        if value.len() >= 4 {
            out = out.replace(value.as_str(), "<REDACTED>");
        }
    }
    out
}

/// The last `n` non-empty lines of `text`, redacted, for a failure message.
pub(crate) fn tail_lines(text: &str, n: usize, extra: &[String]) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let skip = lines.len().saturating_sub(n);
    redact(&lines[skip..].join("\n"), extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_and_finds_complete_urls_only() {
        let raw = "\x1b[2K\x1b[1A\x1b[32mBrowser didn't open? Use the url below\x1b[39m\r\n\
                   https://claude.ai/oauth/authorize?code=true&client_id=abc&state=xyz\r\n";
        let text = strip_ansi(raw);
        assert!(text.contains("Browser didn't open?"));
        assert_eq!(
            find_url(&text, 0, &["claude.ai", "anthropic.com"], false).as_deref(),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=abc&state=xyz")
        );
        let partial = "visit https://claude.ai/oauth/auth";
        assert_eq!(find_url(partial, 0, &[], false), None);
        assert!(find_url(partial, 0, &[], true).is_some());
        assert_eq!(
            find_url("https://evil.example/x \n", 0, &["claude.ai"], false),
            None
        );
    }

    #[test]
    fn finds_token_code_and_prompts() {
        let text = "Your OAuth token (valid for 1 year):\nsk-ant-oat01-AbCdEf_0123456789-xyzXYZ\nStore this";
        assert_eq!(
            find_claude_token(text, false).as_deref(),
            Some("sk-ant-oat01-AbCdEf_0123456789-xyzXYZ")
        );
        assert_eq!(
            find_claude_token("sk-ant-oat01-AbCdEf_0123456789", false),
            None
        );
        assert_eq!(
            find_device_code("2. Enter this one-time code\n   WXYZ-12AB\n", 0).as_deref(),
            Some("WXYZ-12AB")
        );
        let at = find_any_ci("..PASTE CODE HERE if prompted >", 0, &["paste code"]);
        assert_eq!(at, Some(12));
        assert_eq!(find_any_ci("paste code", 3, &["paste code"]), None);
    }

    #[test]
    fn redacts_tokens_keys_and_extra_values() {
        let text = "token sk-ant-oat01-abcdefghijkl key sk-proj-aaaaaaaaaaaaaaaaaaaaaaaa \
                    x xai-aaaaaaaaaaaaaaaaaaaaaaaa g AIzaSyA1234567890abcdefghijk code 4/0AbCd";
        let out = redact(text, &["4/0AbCd".to_owned()]);
        assert!(!out.contains("sk-ant-oat01"));
        assert!(!out.contains("sk-proj"));
        assert!(!out.contains("xai-aaa"));
        assert!(!out.contains("AIzaSy"));
        assert!(!out.contains("4/0AbCd"));
        assert_eq!(out.matches("<REDACTED>").count(), 5);
    }
}
