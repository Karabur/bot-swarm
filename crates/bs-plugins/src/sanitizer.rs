//! Client-side secret & PII sanitizer for outgoing upstream PR diffs (`T5.6`, `SEC-S5`).

use crate::error::{PluginError, Result};
use bs_vault::SecretScrubber;
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Category of sensitive material caught by [`DiffSanitizer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactionKind {
    VaultSecret,
    ApiKeyOrToken,
    PrivateKeyPem,
    EmailAddress,
    LocalHomePath,
    /// A password (in a URL or an assignment) or a high-entropy value assigned to a
    /// secret-like name.
    Credential,
}

/// Record describing a single redaction performed on an outgoing diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionFinding {
    pub kind: RedactionKind,
    pub placeholder: String,
    pub line: Option<usize>,
}

/// One pattern. When the regex has a capture group named `secret`, only that group is
/// replaced (the rest of the match, such as `password=` or `postgres://user:`, stays).
#[derive(Debug, Clone)]
struct Detector {
    re: Regex,
    kind: RedactionKind,
    replacement: &'static str,
    /// Extra check on the replaced text (for example its entropy).
    accept: fn(&str) -> bool,
}

/// Combines [`SecretScrubber`] with regex detectors for API keys and tokens (OpenAI, GitHub,
/// Slack, Google, Stripe, AWS, Linear, GitLab, npm, JWTs, `Bearer`/`Basic` headers), PEM
/// keys, passwords in URLs and assignments, high-entropy values assigned to secret-like
/// names, e-mail addresses, and local home paths (`/Users/<name>/`, `/home/<name>/`,
/// `C:\Users\<name>\`).
#[derive(Debug, Clone)]
pub struct DiffSanitizer {
    scrubber: SecretScrubber,
    detectors: Vec<Detector>,
}

fn always(_: &str) -> bool {
    true
}

fn not_placeholder(value: &str) -> bool {
    !value.starts_with("<REDACTED") && !value.starts_with("$HOME")
}

/// A credential rather than a word: has a digit, or several capitals and small letters
/// ("Bearer Responsibilities" in prose is not a token).
fn token_like(value: &str) -> bool {
    if !not_placeholder(value) {
        return false;
    }
    let upper = value.bytes().filter(u8::is_ascii_uppercase).count();
    let lower = value.bytes().filter(u8::is_ascii_lowercase).count();
    value.bytes().any(|b| b.is_ascii_digit()) || (upper >= 2 && lower >= 2)
}

/// Shannon entropy of `value` in bits per character.
fn shannon_entropy(value: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    let mut total = 0usize;
    for c in value.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
        total += 1;
    }
    if total == 0 {
        return 0.0;
    }
    counts
        .values()
        .map(|&n| {
            let p = n as f64 / total as f64;
            -p * p.log2()
        })
        .sum()
}

/// A value that looks random: long, mixed letters and digits, high entropy, and not a dotted
/// identifier path such as `process.env.API_TOKEN`.
fn looks_random(value: &str) -> bool {
    if value.len() < 16 || !not_placeholder(value) {
        return false;
    }
    let has_digit = value.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = value.bytes().any(|b| b.is_ascii_alphabetic());
    if !has_digit || !has_alpha {
        return false;
    }
    let identifier_path = value.split('.').all(|seg| {
        seg.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }) && value.contains('.');
    !identifier_path && shannon_entropy(value) >= 3.5
}

impl DiffSanitizer {
    /// Builds a [`DiffSanitizer`] wrapping `scrubber`.
    pub fn new(scrubber: SecretScrubber) -> Result<Self> {
        let d = |pat: &str,
                 kind: RedactionKind,
                 replacement: &'static str,
                 accept: fn(&str) -> bool|
         -> Result<Detector> {
            Ok(Detector {
                re: Regex::new(pat)
                    .map_err(|e| PluginError::ManifestValidation(format!("regex error: {e}")))?,
                kind,
                replacement,
                accept,
            })
        };
        use RedactionKind::*;
        let detectors = vec![
            d(
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----|-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----",
                PrivateKeyPem,
                "<REDACTED:PRIVATE_KEY>",
                always,
            )?,
            // Vendor tokens with a recognizable prefix.
            d(
                concat!(
                    r"\b(?:",
                    r"sk-[A-Za-z0-9_-]{16,}",
                    r"|gh[pousr]_[A-Za-z0-9]{20,}",
                    r"|github_pat_[A-Za-z0-9_]{20,}",
                    r"|xox[abprse]-[A-Za-z0-9-]+",
                    r"|xapp-[A-Za-z0-9-]{10,}",
                    r"|AIza[0-9A-Za-z_-]{30,}",
                    r"|(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{10,}",
                    r"|whsec_[A-Za-z0-9]{16,}",
                    r"|(?:AKIA|ASIA|AGPA|AIDA|AROA|ANPA|ANVA|AIPA)[A-Z0-9]{16}",
                    r"|lin_(?:api|oauth)_[A-Za-z0-9]{16,}",
                    r"|glpat-[A-Za-z0-9_-]{20,}",
                    r"|npm_[A-Za-z0-9]{36}",
                    r"|eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}",
                    r")"
                ),
                ApiKeyOrToken,
                "<REDACTED:API_KEY>",
                always,
            )?,
            // `Authorization: Bearer <token>` / `Basic <base64>`.
            d(
                r"(?i)\b(?:bearer|basic)\s+(?P<secret>[A-Za-z0-9._~+/-]{16,}=*)",
                ApiKeyOrToken,
                "<REDACTED:API_KEY>",
                token_like,
            )?,
            // AWS secret access key next to its name.
            d(
                r#"(?i)aws[A-Za-z0-9_.-]{0,20}secret[A-Za-z0-9_.-]{0,20}["']?\s*[:=]\s*["']?(?P<secret>[A-Za-z0-9/+]{40})\b"#,
                ApiKeyOrToken,
                "<REDACTED:API_KEY>",
                always,
            )?,
            // A password in a URL: `scheme://user:password@host`.
            d(
                r"(?i)\b[a-z][a-z0-9+.-]*://[^\s:/@]*:(?P<secret>[^\s@/]+)@",
                Credential,
                "<REDACTED:PASSWORD>",
                not_placeholder,
            )?,
            // A quoted password assignment.
            d(
                r#"(?i)[A-Za-z0-9_.-]*(?:passw(?:or)?d|pwd)["']?\s*[:=]\s*["'](?P<secret>[^"'\n]{6,})["']"#,
                Credential,
                "<REDACTED:PASSWORD>",
                not_placeholder,
            )?,
            // A random-looking value assigned to a secret-like name.
            d(
                r#"(?i)[A-Za-z0-9_.-]*(?:secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential|auth)[A-Za-z0-9_.-]*["']?\s*[:=]\s*["']?(?P<secret>[A-Za-z0-9/+=_.~-]{16,})"#,
                Credential,
                "<REDACTED:SECRET>",
                looks_random,
            )?,
            d(
                r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b",
                EmailAddress,
                "<REDACTED:EMAIL>",
                always,
            )?,
            d(
                r"(?:/Users|/home)/[A-Za-z0-9._-]+/",
                LocalHomePath,
                "$HOME/",
                always,
            )?,
            // `C:\Users\alice\`, also with escaped (`\\`) or forward slashes; the separator
            // after the name stays.
            d(
                r#"(?i)(?P<secret>\b[A-Z]:(?:\\\\|\\|/)Users(?:\\\\|\\|/)[^\\/\s"'<>:]+)(?:\\\\|\\|/)"#,
                LocalHomePath,
                "%USERPROFILE%",
                always,
            )?,
        ];
        Ok(Self {
            scrubber,
            detectors,
        })
    }

    /// Scrubs all secrets, tokens, PEM blocks, passwords, e-mail addresses, and home paths
    /// from `input`.
    pub fn sanitize(&self, input: &str) -> (String, Vec<RedactionFinding>) {
        let mut findings = Vec::new();
        let mut current = self.scrubber.scrub_str(input);

        if current != input {
            for (idx, line) in current.lines().enumerate() {
                if line.contains("<REDACTED:") {
                    findings.push(RedactionFinding {
                        kind: RedactionKind::VaultSecret,
                        placeholder: "<REDACTED:vault>".to_owned(),
                        line: Some(idx + 1),
                    });
                }
            }
        }

        for detector in &self.detectors {
            current = apply_detector(&current, detector, &mut findings);
        }

        (current, findings)
    }
}

fn apply_detector(input: &str, d: &Detector, findings: &mut Vec<RedactionFinding>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_end = 0usize;
    for caps in d.re.captures_iter(input) {
        let Some(range) = caps.name("secret").or_else(|| caps.get(0)) else {
            continue;
        };
        if range.start() < last_end || !(d.accept)(range.as_str()) {
            continue;
        }
        out.push_str(&input[last_end..range.start()]);
        out.push_str(d.replacement);
        let line_num = input[..range.start()]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
            + 1;
        findings.push(RedactionFinding {
            kind: d.kind,
            placeholder: d.replacement.to_owned(),
            line: Some(line_num),
        });
        last_end = range.end();
    }
    out.push_str(&input[last_end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn sanitizes_vault_secrets_api_keys_pem_emails_and_home_paths() -> Result<()> {
        let scrubber = SecretScrubber::from_secrets([("linear", "lin_api_secret_987654321")])?;
        let sanitizer = DiffSanitizer::new(scrubber)?;

        let diff = "\
+ const apiKey = \"sk-proj-abc1234567890XYZ987654\";
+ const gh = \"ghp_1234567890abcdefghij1234567890\";
+ const pem = \"-----BEGIN RSA PRIVATE KEY-----\";
+ const author = \"alice.dev@example.com\";
+ const repo = \"/Users/alice/work/bot-swarm\";
+ const lin = \"lin_api_secret_987654321\";
";

        let (clean, findings) = sanitizer.sanitize(diff);
        assert!(!clean.contains("sk-proj-"));
        assert!(!clean.contains("ghp_1234567890"));
        assert!(!clean.contains("BEGIN RSA PRIVATE KEY"));
        assert!(!clean.contains("alice.dev@example.com"));
        assert!(!clean.contains("/Users/alice/"));
        assert!(!clean.contains("lin_api_secret_987654321"));
        assert!(clean.contains("$HOME/work/bot-swarm"));

        assert!(findings
            .iter()
            .any(|f| f.kind == RedactionKind::VaultSecret));
        assert!(findings
            .iter()
            .any(|f| f.kind == RedactionKind::ApiKeyOrToken));
        assert!(findings
            .iter()
            .any(|f| f.kind == RedactionKind::PrivateKeyPem));
        assert!(findings
            .iter()
            .any(|f| f.kind == RedactionKind::EmailAddress));
        assert!(findings
            .iter()
            .any(|f| f.kind == RedactionKind::LocalHomePath));
        Ok(())
    }

    /// Deny corpus (review-3 P13): none of these secret values may reach an upstream PR.
    #[test]
    fn deny_corpus_never_leaves() -> Result<()> {
        let sanitizer = DiffSanitizer::new(SecretScrubber::empty())?;
        // (line, the secret part that must be gone)
        let corpus: &[(&str, &str)] = &[
            ("stripe = \"sk_live_51HxQzLKa8b9C0d1E2f3G4h5\"", "sk_live_51HxQzLKa8b9C0d1E2f3G4h5"),
            ("STRIPE_TEST=rk_test_4eC39HqLyjWDarjtT1zdp7dc", "rk_test_4eC39HqLyjWDarjtT1zdp7dc"),
            ("hook: whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw", "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"),
            ("aws_access_key_id = AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
            ("key: ASIAY34FZKBOKMUTVV7A", "ASIAY34FZKBOKMUTVV7A"),
            (
                "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
                "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            ),
            (
                "const jwt = 'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U';",
                "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
            ),
            (
                "headers: { Authorization: \"Bearer 8f2b1c9d4e7a6b5c3d2e1f0a9b8c7d6e\" }",
                "8f2b1c9d4e7a6b5c3d2e1f0a9b8c7d6e",
            ),
            ("Authorization: Basic YWxhZGRpbjpvcGVuc2VzYW1l", "YWxhZGRpbjpvcGVuc2VzYW1l"),
            (
                "LINEAR_KEY=lin_api_Xy7Qe2Rk9Lm4Np8Tz1Vb6Wc3Hd5Jf0Gs",
                "lin_api_Xy7Qe2Rk9Lm4Np8Tz1Vb6Wc3Hd5Jf0Gs",
            ),
            ("token: github_pat_11ABCDEFG0123456789_abcdefghijKLMNOP", "github_pat_11ABCDEFG0123456789_abcdefghijKLMNOP"),
            ("gitlab = glpat-xT3k9Lm2Pq8Rv5Ws1Yz0", "glpat-xT3k9Lm2Pq8Rv5Ws1Yz0"),
            ("//registry: npm_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8", "npm_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"),
            ("DATABASE_URL=postgres://app:s3cr3t-P4ss@db.internal:5432/app", "s3cr3t-P4ss"),
            ("mongodb+srv://admin:hunter2hunter2@cluster0.example.net/db", "hunter2hunter2"),
            ("redis://:r3d1sP4ssw0rd@cache:6379", "r3d1sP4ssw0rd"),
            ("db_password = \"correct horse\"", "correct horse"),
            ("\"password\": \"Tr0ub4dor&3\"", "Tr0ub4dor&3"),
            ("const clientSecret = \"9aF3kL0pQ7zX2mN8vB4cR6tY1uI5oP0e\";", "9aF3kL0pQ7zX2mN8vB4cR6tY1uI5oP0e"),
            ("SESSION_TOKEN=Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFi", "Zm9vYmFyYmF6cXV4MTIzNDU2Nzg5MGFi"),
            ("path = \"C:\\Users\\alice\\work\\repo\"", "alice"),
            ("cd C:\\Users\\Bob.Smith\\Desktop", "Bob.Smith"),
            ("open D:/Users/carol/notes.txt", "carol"),
        ];
        for (line, secret) in corpus {
            let (clean, findings) = sanitizer.sanitize(line);
            assert!(!clean.contains(secret), "leaked `{secret}`: {clean}");
            assert!(!findings.is_empty(), "no finding for {line}");
        }
        Ok(())
    }

    /// Ordinary code is not changed (no false positives on common shapes).
    #[test]
    fn ordinary_code_is_left_alone() -> Result<()> {
        let sanitizer = DiffSanitizer::new(SecretScrubber::empty())?;
        for line in [
            "const token = process.env.API_TOKEN;",
            "password: string;",
            "let secret_count = 12345;",
            "const url = \"https://example.com/docs/page\";",
            "fn auth_header(token: &str) -> String {",
            "const accessKey = getAccessKey(config);",
            "if (password.length < 8) return false;",
            "import { tokenize } from \"./lexer\";",
            "const authorizationEndpoint = \"https://login.example.com/oauth/authorize\";",
            "// The bearer responsibilities are documented in the basic configuration guide.",
        ] {
            let (clean, findings) = sanitizer.sanitize(line);
            assert_eq!(clean, line, "{findings:?}");
        }
        Ok(())
    }
}
