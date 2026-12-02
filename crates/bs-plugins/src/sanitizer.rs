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
}

/// Record describing a single redaction performed on an outgoing diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionFinding {
    pub kind: RedactionKind,
    pub placeholder: String,
    pub line: Option<usize>,
}

/// Combines [`SecretScrubber`] with regex detectors for API keys, PEM keys, emails, and
/// local home directory paths (`/Users/<name>/` and `/home/<name>/`).
#[derive(Debug, Clone)]
pub struct DiffSanitizer {
    scrubber: SecretScrubber,
    pem_re: Regex,
    api_key_re: Regex,
    email_re: Regex,
    home_path_re: Regex,
}

impl DiffSanitizer {
    /// Builds a [`DiffSanitizer`] wrapping `scrubber`.
    pub fn new(scrubber: SecretScrubber) -> Result<Self> {
        let compile = |pat: &str| -> Result<Regex> {
            Regex::new(pat)
                .map_err(|e| PluginError::ManifestValidation(format!("regex error: {e}")))
        };
        Ok(Self {
            scrubber,
            pem_re: compile(
                r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----|-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----",
            )?,
            api_key_re: compile(
                r"\b(?:sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|xox[abprs]-[A-Za-z0-9-]+|AIza[0-9A-Za-z_-]{30,})",
            )?,
            email_re: compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b")?,
            home_path_re: compile(r"(?:/Users|/home)/[A-Za-z0-9._-]+/")?,
        })
    }

    /// Scrubs all secrets, tokens, PEM blocks, email addresses, and home paths from `input`.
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

        current = apply_regex_redaction(
            &current,
            &self.pem_re,
            RedactionKind::PrivateKeyPem,
            "<REDACTED:PRIVATE_KEY>",
            &mut findings,
        );
        current = apply_regex_redaction(
            &current,
            &self.api_key_re,
            RedactionKind::ApiKeyOrToken,
            "<REDACTED:API_KEY>",
            &mut findings,
        );
        current = apply_regex_redaction(
            &current,
            &self.email_re,
            RedactionKind::EmailAddress,
            "<REDACTED:EMAIL>",
            &mut findings,
        );
        current = apply_regex_redaction(
            &current,
            &self.home_path_re,
            RedactionKind::LocalHomePath,
            "$HOME/",
            &mut findings,
        );

        (current, findings)
    }
}

fn apply_regex_redaction(
    input: &str,
    re: &Regex,
    kind: RedactionKind,
    replacement: &str,
    findings: &mut Vec<RedactionFinding>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_end = 0usize;
    for mat in re.find_iter(input) {
        out.push_str(&input[last_end..mat.start()]);
        out.push_str(replacement);
        let line_num = input[..mat.start()].bytes().filter(|&b| b == b'\n').count() + 1;
        findings.push(RedactionFinding {
            kind,
            placeholder: replacement.to_owned(),
            line: Some(line_num),
        });
        last_end = mat.end();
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
}
