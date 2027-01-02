//! `bot-swarm-daemon provider status|login|logout`.
//!
//! `login` runs the interactive sign-in in this terminal (the login CLI opens the browser on
//! this machine or prints the link), then hands the captured credential to the running daemon
//! over the `0600` admin socket. The daemon stores it in the encrypted vault, so the vault
//! must be unsealed first.

use crate::admin::{admin_socket_path, query_admin_uds, AdminRequest, AdminResponse, AdminSecret};
use anyhow::{bail, Context, Result};
use bs_runtime::{
    default_search_path, ProviderAuth, ProviderAuthConfig, ProviderId, ProviderStatus, SignInEvent,
    SignInMethod, SignInStep, StepSink,
};
use bs_storage::AppPaths;
use bs_vault::{InMemorySecretStore, SecretStore, VaultLockState};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::Zeroizing;

/// Parses a provider name (`claude`, `codex`, `agy`, `grok`, `anthropic`, `openai`, `gemini`, `xai`).
pub fn parse_provider_arg(raw: &str) -> Result<ProviderId> {
    ProviderId::parse(raw).with_context(|| {
        format!(
            "unknown provider `{raw}` (expected one of: {})",
            ProviderId::ALL.map(ProviderId::as_str).join(", ")
        )
    })
}

/// Picks the sign-in method: `--method` or the provider's preferred method.
pub fn resolve_method(provider: ProviderId, raw: Option<&str>) -> Result<SignInMethod> {
    let Some(raw) = raw else {
        return provider
            .methods()
            .first()
            .copied()
            .context("provider has no sign-in method");
    };
    let method = SignInMethod::parse(raw).with_context(|| format!("unknown method `{raw}`"))?;
    if !provider.methods().contains(&method) {
        bail!(
            "`{provider}` supports: {}",
            provider
                .methods()
                .iter()
                .map(|m| m.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(method)
}

/// Human-readable status table.
pub fn format_status(statuses: &[ProviderStatus]) -> String {
    let mut out = String::new();
    for s in statuses {
        let state = if s.signed_in {
            format!(
                "signed in ({})",
                s.method.map(SignInMethod::as_str).unwrap_or("unknown")
            )
        } else {
            "signed out".to_owned()
        };
        let installed = match (s.kind.as_str(), s.installed) {
            ("cli", true) => s.version.clone().unwrap_or_else(|| "installed".to_owned()),
            ("cli", false) => "not installed".to_owned(),
            _ => "api key".to_owned(),
        };
        out.push_str(&format!(
            "{:<10} {:<28} {}",
            s.provider.as_str(),
            state,
            installed
        ));
        if let Some(account) = &s.account {
            out.push_str(&format!("  {account}"));
        }
        if let Some(detail) = &s.detail {
            out.push_str(&format!("  ({detail})"));
        }
        out.push('\n');
    }
    out
}

pub(crate) async fn admin(home: &Path, req: &AdminRequest) -> Result<AdminResponse> {
    let sock = admin_socket_path(&AppPaths::new(home));
    query_admin_uds(&sock, req).await.with_context(|| {
        format!(
            "cannot reach the running daemon at {}; start `bot-swarm-daemon run` first",
            sock.display()
        )
    })
}

fn expect_ok(resp: AdminResponse) -> Result<()> {
    match resp {
        AdminResponse::ProviderOk => Ok(()),
        AdminResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected admin response: {other:?}"),
    }
}

/// `provider status`.
pub async fn provider_status(home: &Path, json: bool) -> Result<()> {
    match admin(home, &AdminRequest::ProviderStatus).await? {
        AdminResponse::Providers { providers } => {
            if json {
                println!("{}", serde_json::to_string_pretty(&providers)?);
            } else {
                print!("{}", format_status(&providers));
            }
            Ok(())
        }
        AdminResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected admin response: {other:?}"),
    }
}

/// `provider logout <provider>`.
pub async fn provider_logout(home: &Path, provider: &str) -> Result<()> {
    let provider = parse_provider_arg(provider)?;
    expect_ok(
        admin(
            home,
            &AdminRequest::ProviderLogout {
                provider: provider.as_str().to_owned(),
            },
        )
        .await?,
    )?;
    println!("Signed out of {}.", provider.display_name());
    Ok(())
}

/// `provider login <provider> [--method …]`.
pub async fn provider_login(home: &Path, provider: &str, method: Option<&str>) -> Result<()> {
    let provider = parse_provider_arg(provider)?;
    let method = resolve_method(provider, method)?;

    match admin(home, &AdminRequest::Status).await? {
        AdminResponse::Status(report) if report.vault_state == VaultLockState::Unlocked => {}
        AdminResponse::Status(report) => bail!(
            "the vault is {:?}; run `bot-swarm-daemon unseal` first (provider credentials are \
             stored in the encrypted vault)",
            report.vault_state
        ),
        AdminResponse::Error { message } => bail!("{message}"),
        other => bail!("unexpected admin response: {other:?}"),
    }

    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    let config = ProviderAuthConfig::new(home, default_search_path(user_home.as_deref()));
    // The flow captures into memory only; the daemon persists into the vault.
    let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());
    let auth = Arc::new(ProviderAuth::new(config, store));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<SignInEvent>();
    let sink: StepSink = Arc::new(move |ev| {
        let _ = tx.send(ev);
    });
    println!(
        "Signing in to {} ({})…",
        provider.display_name(),
        method.label_for(provider)
    );
    let flow = auth.begin_sign_in(provider, method, sink)?;
    let account = loop {
        let Some(event) = rx.recv().await else {
            bail!("sign-in ended unexpectedly");
        };
        match event.step {
            SignInStep::Progress { message } => println!("  {message}"),
            SignInStep::OpenUrl { url } => {
                println!("\nOpen this link in a browser to sign in:\n\n  {url}\n");
            }
            SignInStep::ShowDeviceCode { code, url } => {
                println!("\nOpen {url}\nand enter the code:  {code}\n");
            }
            SignInStep::NeedInput { prompt, secret } => {
                let value = tokio::task::spawn_blocking(move || read_input(&prompt, secret))
                    .await
                    .context("input reader stopped")??;
                auth.submit_input(&flow, value).await?;
            }
            SignInStep::Done { account } => break account,
            SignInStep::Failed { reason } => bail!("sign-in failed: {reason}"),
        }
    };

    let captured = auth.captured_secrets(provider);
    if captured.is_empty() {
        expect_ok(
            admin(
                home,
                &AdminRequest::ProviderRecordSignIn {
                    provider: provider.as_str().to_owned(),
                    method: method.as_str().to_owned(),
                    account: account.clone(),
                },
            )
            .await?,
        )?;
    }
    for (secret_name, value) in captured {
        expect_ok(
            admin(
                home,
                &AdminRequest::ProviderImport {
                    provider: provider.as_str().to_owned(),
                    method: method.as_str().to_owned(),
                    secret_name,
                    value: AdminSecret(value.to_string()),
                    account: account.clone(),
                },
            )
            .await?,
        )?;
    }
    match account {
        Some(account) => println!("Signed in to {} as {account}.", provider.display_name()),
        None => println!("Signed in to {}.", provider.display_name()),
    }
    Ok(())
}

/// Reads one line from stdin; secrets are read with terminal echo off.
pub(crate) fn read_input(prompt: &str, secret: bool) -> Result<Zeroizing<String>> {
    use std::io::{BufRead, Write};
    eprint!("{prompt}: ");
    let _ = std::io::stderr().flush();
    let guard = if secret { EchoGuard::disable() } else { None };
    let mut line = Zeroizing::new(String::new());
    let read = std::io::stdin().lock().read_line(&mut line);
    if guard.is_some() {
        eprintln!();
    }
    drop(guard);
    if read.context("failed to read from stdin")? == 0 {
        bail!("no input (stdin closed)");
    }
    Ok(Zeroizing::new(
        line.trim_end_matches(['\r', '\n']).to_owned(),
    ))
}

/// Turns terminal echo off for stdin until dropped (no-op when stdin is not a TTY).
struct EchoGuard {
    saved: libc::termios,
}

impl EchoGuard {
    fn disable() -> Option<Self> {
        // SAFETY: plain termios calls on fd 0 with a zero-initialised, then filled, struct.
        unsafe {
            if libc::isatty(0) != 1 {
                return None;
            }
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return None;
            }
            let mut quiet = saved;
            quiet.c_lflag &= !libc::ECHO;
            if libc::tcsetattr(0, libc::TCSANOW, &quiet) != 0 {
                return None;
            }
            Some(Self { saved })
        }
    }
}

impl Drop for EchoGuard {
    fn drop(&mut self) {
        // SAFETY: restores the attributes read in `disable`.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.saved);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_providers_and_methods() -> Result<()> {
        assert_eq!(parse_provider_arg("cli:claude")?, ProviderId::Claude);
        assert_eq!(parse_provider_arg("grok")?, ProviderId::Grok);
        assert_eq!(parse_provider_arg("cli:grok")?, ProviderId::Grok);
        assert_eq!(parse_provider_arg("xai")?, ProviderId::Xai);
        assert!(parse_provider_arg("cursor").is_err());
        assert_eq!(
            resolve_method(ProviderId::Claude, None)?,
            SignInMethod::SetupToken
        );
        assert_eq!(
            resolve_method(ProviderId::Codex, Some("device-code"))?,
            SignInMethod::DeviceCode
        );
        assert_eq!(
            resolve_method(ProviderId::Grok, None)?,
            SignInMethod::Browser
        );
        assert_eq!(
            resolve_method(ProviderId::Grok, Some("device-code"))?,
            SignInMethod::DeviceCode
        );
        assert_eq!(resolve_method(ProviderId::Xai, None)?, SignInMethod::ApiKey);
        assert!(resolve_method(ProviderId::Openai, Some("setup-token")).is_err());
        Ok(())
    }
}
