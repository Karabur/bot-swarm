//! The `gh` extension: the GitHub CLI works, and its token never enters the sandbox.
//!
//! `gh` is not git: it calls the GitHub API with its own login. `gh` can send its requests as
//! plain HTTP over a Unix socket (`http_unix_socket`). The extension points `gh` at the session
//! gateway, and the gateway replaces the placeholder token with the real one and forwards over
//! TLS. So there is no TLS interception and no certificate work.
//!
//! What it opens:
//! - Three gateway hosts: `api.github.com` and `uploads.github.com` with the token, and
//!   `*.githubusercontent.com` without one (downloads).
//! - A Bot-owned `gh` config directory (`GH_CONFIG_DIR`) and a placeholder `GH_TOKEN`.
//!
//! Which token: a token stored for the Bot, for its project or globally. If there is none, the
//! user's own `gh` login. In that case the Bot acts as the user, and the notice says so.
//!
//! Limits: the Bot cannot read the token, but it can do everything the token allows. Only
//! github.com is covered, not GitHub Enterprise hosts.

use crate::contract::{
    Applicability, AuthScheme, Ceiling, Contribution, ExtensionError, ExtensionHost,
    ExtensionManifest, GeneratedFile, HttpRoute, SandboxExtension, SecretOwner,
    SessionSecurityContext, UserNotice, SECRET_KIND_GITHUB_TOKEN,
};

/// Identifier of the built-in gh extension.
pub const GH_EXTENSION_ID: &str = "bundled.sandbox.gh";

/// Start of `GH_TOKEN` inside the sandbox. `gh` needs some value to treat itself as signed in.
/// The gateway replaces it; GitHub never sees it. See [`gh_placeholder_token`].
pub const GH_PLACEHOLDER_TOKEN: &str = "bot-swarm-placeholder-the-gateway-adds-the-real-token";

/// The full `GH_TOKEN` of a session: [`GH_PLACEHOLDER_TOKEN`] and the session gateway token.
///
/// The gateway's Unix door serves a route with a stored credential only to a request that
/// carries the session token, so `gh` sends it as the end of its own placeholder.
pub fn gh_placeholder_token(gateway_token: &str) -> String {
    format!("{GH_PLACEHOLDER_TOKEN}-{gateway_token}")
}

/// GitHub API hosts that get the token.
const TOKEN_HOSTS: &[&str] = &["api.github.com", "uploads.github.com"];
/// Download hosts that `gh` follows redirects to. They get no token.
const PLAIN_HOSTS: &[&str] = &["*.githubusercontent.com"];
/// File name of the generated `gh` config.
const CONFIG_FILE: &str = "config.yml";

/// The built-in gh extension.
#[derive(Debug, Clone)]
pub struct GhExtension {
    manifest: ExtensionManifest,
}

impl Default for GhExtension {
    fn default() -> Self {
        Self::new()
    }
}

impl GhExtension {
    /// Creates the extension with its fixed manifest.
    pub fn new() -> Self {
        Self {
            manifest: ExtensionManifest {
                id: GH_EXTENSION_ID.to_owned(),
                version: "1.0.0".to_owned(),
                description: "Lets the Bot use the GitHub CLI (`gh`). The token stays outside \
                              the sandbox."
                    .to_owned(),
                uses: Vec::new(),
                ceiling: Ceiling {
                    env: vec![
                        "GH_CONFIG_DIR".to_owned(),
                        "GH_TOKEN".to_owned(),
                        "GH_PROMPT_DISABLED".to_owned(),
                        "GH_NO_UPDATE_NOTIFIER".to_owned(),
                    ],
                    brokers: vec!["http_injector".to_owned()],
                    http_hosts: TOKEN_HOSTS
                        .iter()
                        .chain(PLAIN_HOSTS)
                        .map(|host| (*host).to_owned())
                        .collect(),
                    secrets: vec![SECRET_KIND_GITHUB_TOKEN.to_owned()],
                    ..Ceiling::default()
                },
                default_enabled: true,
            },
        }
    }
}

impl SandboxExtension for GhExtension {
    fn manifest(&self) -> &ExtensionManifest {
        &self.manifest
    }

    fn detect(&self, ctx: &SessionSecurityContext, host: &dyn ExtensionHost) -> Applicability {
        if host.find_host_binary("gh").is_none() {
            return Applicability::NotApplicable("gh is not installed on this machine".to_owned());
        }
        if ctx.gateway.is_none() {
            return Applicability::NotApplicable("the session has no gateway".to_owned());
        }
        if host.secret_refs(SECRET_KIND_GITHUB_TOKEN, ctx).is_empty() {
            return Applicability::NotApplicable(
                "no GitHub login: sign in with `gh auth login`, or add a Bot token in Settings"
                    .to_owned(),
            );
        }
        Applicability::Applies
    }

    fn prepare(
        &self,
        ctx: &SessionSecurityContext,
        host: &dyn ExtensionHost,
    ) -> Result<Contribution, ExtensionError> {
        let gateway = ctx
            .gateway
            .as_ref()
            .ok_or_else(|| ExtensionError::Unavailable("the session has no gateway".to_owned()))?;
        let token = host
            .secret_refs(SECRET_KIND_GITHUB_TOKEN, ctx)
            .into_iter()
            .next()
            .ok_or_else(|| ExtensionError::Unavailable("no GitHub login".to_owned()))?;

        let mut contribution = Contribution::default();
        // `gh` writes YAML with double-quoted strings; a socket path has no quote in it, but
        // strip one anyway so that a path can never end the string.
        let socket = gateway.socket.to_string_lossy().replace('"', "");
        contribution.files.push(GeneratedFile {
            name: CONFIG_FILE.to_owned(),
            contents: format!(
                "# Generated by Bot Swarm for this session. Changes are lost.\n\
                 version: \"1\"\n\
                 git_protocol: https\n\
                 prompt: disabled\n\
                 http_unix_socket: \"{socket}\"\n"
            ),
            executable: false,
        });
        let config_dir = ctx.extension_dir(GH_EXTENSION_ID);
        contribution.env.insert(
            "GH_CONFIG_DIR".to_owned(),
            config_dir.to_string_lossy().into_owned(),
        );
        contribution
            .env
            .insert("GH_TOKEN".to_owned(), gh_placeholder_token(&gateway.token));
        contribution
            .env
            .insert("GH_PROMPT_DISABLED".to_owned(), "1".to_owned());
        contribution
            .env
            .insert("GH_NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned());

        for api_host in TOKEN_HOSTS {
            contribution.http_routes.push(HttpRoute::with_credential(
                *api_host,
                token.clone(),
                AuthScheme::Token,
            ));
        }
        for plain_host in PLAIN_HOSTS {
            contribution
                .http_routes
                .push(HttpRoute::passthrough(*plain_host));
        }

        let label = &token.label;
        if token.owner == SecretOwner::User {
            contribution.notices.push(UserNotice {
                text: format!(
                    "This Bot uses GitHub as you ({label}), with every right of your `gh` \
                     login. To limit it, add a Bot token in Settings."
                ),
            });
            contribution.preamble = Some(format!(
                "GitHub: `gh` works. It acts as the user ({label}), so every action is done in \
                 the user's name. You cannot read the token, and `gh auth` commands do not work."
            ));
        } else {
            contribution.notices.push(UserNotice {
                text: format!("This Bot uses GitHub with the token: {label}."),
            });
            contribution.preamble = Some(format!(
                "GitHub: `gh` works with a token that the user stored for this purpose \
                 ({label}). You cannot read the token, and `gh auth` commands do not work."
            ));
        }
        Ok(contribution)
    }
}
