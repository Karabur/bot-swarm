//! Sign-in driver tests against fake `claude` / `codex` / `agy` scripts that mimic the real
//! CLIs' prompts (ANSI noise included). No real provider is contacted.

use super::*;
use bs_vault::InMemorySecretStore;
use std::os::unix::fs::PermissionsExt;
use tokio::sync::mpsc::UnboundedReceiver;

const STEP_WAIT: Duration = Duration::from_secs(15);
const FAKE_TOKEN: &str = "sk-ant-oat01-FAKEtoken_0123456789abcdefghijklmnop-XYZ";

struct Harness {
    _tmp: tempfile::TempDir,
    bin: PathBuf,
    log: PathBuf,
    auth: Arc<ProviderAuth>,
    store: Arc<InMemorySecretStore>,
}

fn harness() -> anyhow::Result<Harness> {
    let tmp = tempfile::tempdir()?;
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin)?;
    let log = tmp.path().join("log.txt");
    let store = Arc::new(InMemorySecretStore::new());
    let mut config = ProviderAuthConfig::new(&tmp.path().join("bshome"), vec![bin.clone()]);
    config.flow_timeout = Duration::from_secs(30);
    let auth = Arc::new(ProviderAuth::new(
        config,
        Arc::clone(&store) as Arc<dyn SecretStore>,
    ));
    Ok(Harness {
        _tmp: tmp,
        bin,
        log,
        auth,
        store,
    })
}

fn write_script(dir: &Path, name: &str, body: &str) -> anyhow::Result<()> {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn sink() -> (StepSink, UnboundedReceiver<SignInEvent>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let sink: StepSink = Arc::new(move |ev| {
        let _ = tx.send(ev);
    });
    (sink, rx)
}

async fn next_step(rx: &mut UnboundedReceiver<SignInEvent>) -> anyhow::Result<SignInStep> {
    let ev = tokio::time::timeout(STEP_WAIT, rx.recv())
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for a sign-in step"))?
        .ok_or_else(|| anyhow::anyhow!("sign-in event channel closed"))?;
    Ok(ev.step)
}

/// Skips `Progress` steps.
async fn next_real_step(rx: &mut UnboundedReceiver<SignInEvent>) -> anyhow::Result<SignInStep> {
    loop {
        match next_step(rx).await? {
            SignInStep::Progress { .. } => continue,
            other => return Ok(other),
        }
    }
}

/// Mimics `claude setup-token`: an Ink TUI that shows the sign-in URL and a paste prompt,
/// then prints the long-lived token and waits for Enter.
fn fake_claude_setup_token(log: &Path) -> String {
    format!(
        r#"if [ "$1" = "--version" ]; then echo "2.1.332 (Claude Code)"; exit 0; fi
{{ echo "argv=$*"; echo "HOME=$HOME"; echo "CLAUDE_CONFIG_DIR=$CLAUDE_CONFIG_DIR"; echo "TOKEN_ENV=${{CLAUDE_CODE_OAUTH_TOKEN:-unset}}"; [ -t 0 ] && echo "tty=yes"; }} >> "{log}"
printf '\033[?25l\033[2K\033[1A\033[2K\033[G\033[1mBrowser didn'"'"'t open? Use the url below to sign in\033[22m\r\n\r\n'
printf '\033[33mhttps://claude.ai/oauth/authorize?code=true&client_id=9d1c&response_type=code&scope=user%%3Ainference&state=abcDEF\033[39m\r\n\r\n'
printf 'Paste code here if prompted > '
read -r code
if [ "$code" != "good-code#abcDEF" ]; then
  printf '\r\n\033[31mOAuth error: Invalid code\033[39m\r\n'
  exit 1
fi
printf '\033[2K\033[1A\033[2K\033[G\033[32m✓\033[39m Long-lived authentication token created\r\n'
printf 'Your OAuth token (valid for 1 year):\r\n\r\n\033[33m{token}\033[39m\r\n\r\n'
printf '\033[2mStore this token securely. You won'"'"'t be able to see it again.\033[22m\r\n'
read -r _
exit 0
"#,
        log = log.display(),
        token = FAKE_TOKEN,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_setup_token_pty_flow_captures_token() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(&h.bin, "claude", &fake_claude_setup_token(&h.log))?;
    let (sink, mut rx) = sink();
    let flow = h
        .auth
        .begin_sign_in(ProviderId::Claude, SignInMethod::SetupToken, sink)?;

    // The URL and the paste prompt arrive in either order.
    let mut url = None;
    let mut asked = false;
    while url.is_none() || !asked {
        match next_real_step(&mut rx).await? {
            SignInStep::OpenUrl { url: u } => url = Some(u),
            SignInStep::NeedInput { secret: true, .. } => asked = true,
            other => anyhow::bail!("unexpected step {other:?}"),
        }
    }
    assert_eq!(
        url.as_deref(),
        Some("https://claude.ai/oauth/authorize?code=true&client_id=9d1c&response_type=code&scope=user%3Ainference&state=abcDEF")
    );
    h.auth
        .submit_input(&flow, Zeroizing::new("good-code#abcDEF".to_owned()))
        .await?;
    let done = loop {
        match next_real_step(&mut rx).await? {
            SignInStep::NeedInput { .. } => continue,
            other => break other,
        }
    };
    assert_eq!(done, SignInStep::Done { account: None });
    assert_eq!(
        h.store.get_secret(SECRET_CLAUDE_OAUTH)?.as_str(),
        FAKE_TOKEN
    );

    let log = std::fs::read_to_string(&h.log)?;
    let cfg = h.auth.config();
    assert!(log.contains("argv=setup-token"), "{log}");
    assert!(
        log.contains("tty=yes"),
        "setup-token must run in a PTY: {log}"
    );
    assert!(log.contains(&format!("HOME={}", cfg.claude_login_home().display())));
    assert!(log.contains(&format!(
        "CLAUDE_CONFIG_DIR={}",
        cfg.claude_config_dir().display()
    )));
    assert!(log.contains("TOKEN_ENV=unset"), "{log}");

    let status = h.auth.status(ProviderId::Claude).await;
    assert!(status.installed && status.signed_in);
    assert_eq!(status.method, Some(SignInMethod::SetupToken));
    assert_eq!(status.version.as_deref(), Some("2.1.332 (Claude Code)"));
    let json = serde_json::to_string(&status)?;
    assert!(!json.contains("sk-ant"), "status must not carry the token");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_setup_token_rejected_code_fails_without_echoing_it() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(&h.bin, "claude", &fake_claude_setup_token(&h.log))?;
    let (sink, mut rx) = sink();
    let flow = h
        .auth
        .begin_sign_in(ProviderId::Claude, SignInMethod::SetupToken, sink)?;
    loop {
        if let SignInStep::NeedInput { .. } = next_real_step(&mut rx).await? {
            break;
        }
    }
    h.auth
        .submit_input(&flow, Zeroizing::new("wrong-code-1234".to_owned()))
        .await?;
    let reason = loop {
        match next_real_step(&mut rx).await? {
            SignInStep::Failed { reason } => break reason,
            SignInStep::OpenUrl { .. } | SignInStep::NeedInput { .. } => continue,
            other => anyhow::bail!("unexpected {other:?}"),
        }
    };
    assert!(reason.contains("Invalid code"), "{reason}");
    assert!(!reason.contains("wrong-code-1234"), "{reason}");
    assert!(h.store.list_secret_names()?.is_empty());
    assert!(!h.auth.status(ProviderId::Claude).await.signed_in);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_kills_the_login_process() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(
        &h.bin,
        "claude",
        "printf 'https://claude.ai/oauth/authorize?x=1\\r\\nPaste code here > '\nsleep 600\n",
    )?;
    let (sink, mut rx) = sink();
    let flow = h
        .auth
        .begin_sign_in(ProviderId::Claude, SignInMethod::SetupToken, sink)?;
    loop {
        if let SignInStep::NeedInput { .. } = next_real_step(&mut rx).await? {
            break;
        }
    }
    h.auth.cancel(&flow)?;
    let step = loop {
        match next_real_step(&mut rx).await? {
            SignInStep::OpenUrl { .. } | SignInStep::NeedInput { .. } => continue,
            other => break other,
        }
    };
    assert_eq!(
        step,
        SignInStep::Failed {
            reason: "Sign-in cancelled.".to_owned()
        }
    );
    assert!(matches!(
        h.auth.cancel(&flow),
        Err(ProviderError::FlowNotFound(_))
    ));
    Ok(())
}

#[tokio::test]
async fn paste_token_and_api_key_store_one_credential_and_sign_out() -> anyhow::Result<()> {
    let h = harness()?;
    let (sink, mut rx) = sink();
    let flow = h.auth.begin_sign_in(
        ProviderId::Claude,
        SignInMethod::PasteToken,
        Arc::clone(&sink),
    )?;
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::NeedInput { secret: true, .. }
    ));
    h.auth
        .submit_input(&flow, Zeroizing::new(format!("  {FAKE_TOKEN}\n")))
        .await?;
    assert_eq!(
        next_real_step(&mut rx).await?,
        SignInStep::Done { account: None }
    );
    assert_eq!(
        h.store.get_secret(SECRET_CLAUDE_OAUTH)?.as_str(),
        FAKE_TOKEN
    );
    let status = h.auth.status(ProviderId::Claude).await;
    assert_eq!(status.method, Some(SignInMethod::PasteToken));
    assert!(!status.installed, "no claude binary in this test");

    // Switching to an API key replaces the token.
    let flow = h
        .auth
        .begin_sign_in(ProviderId::Claude, SignInMethod::ApiKey, Arc::clone(&sink))?;
    next_real_step(&mut rx).await?;
    h.auth
        .submit_input(
            &flow,
            Zeroizing::new("sk-ant-api03-abcdefghijklmnop".to_owned()),
        )
        .await?;
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::Done { .. }
    ));
    assert_eq!(h.store.list_secret_names()?, vec![SECRET_CLAUDE_API_KEY]);
    let cred = h
        .auth
        .cli_credential(CliHarnessKind::Claude)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        cred.env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("sk-ant-api03-abcdefghijklmnop")
    );
    assert!(!cred.env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));

    // A wrong-looking token is rejected and stores nothing new.
    let flow = h.auth.begin_sign_in(
        ProviderId::Claude,
        SignInMethod::PasteToken,
        Arc::clone(&sink),
    )?;
    next_real_step(&mut rx).await?;
    h.auth
        .submit_input(&flow, Zeroizing::new("not-a-token".to_owned()))
        .await?;
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::Failed { .. }
    ));

    h.auth.sign_out(ProviderId::Claude).await?;
    assert!(h.store.list_secret_names()?.is_empty());
    assert!(!h.auth.status(ProviderId::Claude).await.signed_in);
    let err = h
        .auth
        .cli_credential(CliHarnessKind::Claude)
        .expect_err("signed out");
    assert!(err.contains("Providers & Sign-in"), "{err}");
    Ok(())
}

#[tokio::test]
async fn claude_credential_uses_app_dirs_and_strips_host_credentials() -> anyhow::Result<()> {
    let h = harness()?;
    h.store
        .put_secret(SECRET_CLAUDE_OAUTH, Zeroizing::new(FAKE_TOKEN.to_owned()))?;
    let cred = h
        .auth
        .cli_credential(CliHarnessKind::Claude)
        .map_err(anyhow::Error::msg)?;
    let cfg = h.auth.config();
    assert_eq!(
        cred.env.get("CLAUDE_CODE_OAUTH_TOKEN").map(String::as_str),
        Some(FAKE_TOKEN)
    );
    assert_eq!(
        cred.env.get("CLAUDE_CONFIG_DIR").map(PathBuf::from),
        Some(cfg.claude_config_dir())
    );
    assert!(cfg.claude_config_dir().is_dir());
    assert_eq!(cred.writable, vec![cfg.claude_config_dir()]);
    for key in [
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_AUTH_TOKEN",
    ] {
        assert!(cred.env_remove.iter().any(|k| k == key), "{key}");
    }
    assert!(cred.denied.contains(&cfg.provider_dir(ProviderId::Codex)));
    assert!(cred.denied.contains(&cfg.provider_dir(ProviderId::Agy)));
    assert_eq!(cred.scrub.len(), 1);
    let debug = format!("{cred:?}");
    assert!(
        !debug.contains(FAKE_TOKEN),
        "Debug must not print the token"
    );

    h.store.set_locked(true);
    let err = h
        .auth
        .cli_credential(CliHarnessKind::Claude)
        .expect_err("locked");
    assert!(err.contains("locked"), "{err}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_device_code_flow_uses_app_codex_home() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(
        &h.bin,
        "codex",
        &format!(
            r#"echo "argv=$* CODEX_HOME=$CODEX_HOME" >> "{log}"
echo "Follow these steps to sign in with ChatGPT using device code authorization:"
echo
echo "1. Open this link in your browser and sign in to your account"
echo "   https://auth.openai.com/codex/device"
echo
echo "2. Enter this one-time code (expires in 15 minutes)"
echo "   WXYZ-12AB"
sleep 1
printf '{{"tokens":{{"id_token":"x"}}}}' > "$CODEX_HOME/auth.json"
echo "Successfully logged in"
"#,
            log = h.log.display()
        ),
    )?;
    let (sink, mut rx) = sink();
    h.auth
        .begin_sign_in(ProviderId::Codex, SignInMethod::DeviceCode, sink)?;
    assert_eq!(
        next_real_step(&mut rx).await?,
        SignInStep::ShowDeviceCode {
            code: "WXYZ-12AB".to_owned(),
            url: "https://auth.openai.com/codex/device".to_owned()
        }
    );
    assert_eq!(
        next_real_step(&mut rx).await?,
        SignInStep::Done { account: None }
    );
    let log = std::fs::read_to_string(&h.log)?;
    let home = h.auth.config().codex_home();
    assert!(
        log.contains(r#"argv=login -c cli_auth_credentials_store="file" --device-auth"#),
        "{log}"
    );
    assert!(log.contains(&format!("CODEX_HOME={}", home.display())));
    assert!(std::fs::read_to_string(home.join("config.toml"))?
        .contains("cli_auth_credentials_store = \"file\""));
    let status = h.auth.status(ProviderId::Codex).await;
    assert!(status.signed_in);
    assert_eq!(status.method, Some(SignInMethod::DeviceCode));
    let cred = h
        .auth
        .cli_credential(CliHarnessKind::Codex)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        cred.env.get("CODEX_HOME").map(PathBuf::from),
        Some(home.clone())
    );
    assert_eq!(cred.writable, vec![home.clone()]);

    h.auth.sign_out(ProviderId::Codex).await?;
    assert!(!home.join("auth.json").exists());
    assert!(h.auth.cli_credential(CliHarnessKind::Codex).is_err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_api_key_goes_through_stdin_not_argv() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(
        &h.bin,
        "codex",
        &format!(
            r#"echo "argv=$*" >> "{log}"
read -r key
case "$key" in sk-*) printf '{{"OPENAI_API_KEY":"%s"}}' "$key" > "$CODEX_HOME/auth.json"; echo "Successfully logged in";;
  *) echo "bad key" >&2; exit 1;;
esac
"#,
            log = h.log.display()
        ),
    )?;
    let (sink, mut rx) = sink();
    let flow = h
        .auth
        .begin_sign_in(ProviderId::Codex, SignInMethod::ApiKey, sink)?;
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::NeedInput { secret: true, .. }
    ));
    h.auth
        .submit_input(&flow, Zeroizing::new("sk-test-0123456789abcdef".to_owned()))
        .await?;
    assert_eq!(
        next_real_step(&mut rx).await?,
        SignInStep::Done { account: None }
    );
    let log = std::fs::read_to_string(&h.log)?;
    assert!(log.contains("--with-api-key"), "{log}");
    assert!(
        !log.contains("sk-test"),
        "the key must never be in argv: {log}"
    );
    assert!(h.store.list_secret_names()?.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_google_oob_flow_in_pty() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(
        &h.bin,
        "agy",
        &format!(
            r#"{{ echo "HOME=$HOME"; echo "FILE=$AGY_CLI_FORCE_FILE_TOKEN_STORAGE"; echo "OOB=$ANTIGRAVITY_REMOTE_OOB_AUTH"; }} >> "{log}"
printf '\033[1mSelect login method:\033[22m\r\n> Google\r\n  Other sign-in options\r\n'
read -r _
printf 'Open this URL to sign in:\r\nhttps://accounts.google.com/o/oauth2/auth?client_id=x&redirect_uri=urn%%3Aietf%%3Awg%%3Aoauth%%3A2.0%%3Aoob\r\n'
printf 'Enter the authorization code: '
read -r code
if [ "$code" = "4/0good" ]; then
  mkdir -p "$HOME/.gemini" && echo token > "$HOME/.gemini/token.json"
  printf '\r\nSigned in as dev@example.com\r\n'
else
  printf '\r\nInvalid authorization code\r\n'
fi
read -r cmd
echo "cmd=$cmd" >> "{log}"
"#,
            log = h.log.display()
        ),
    )?;
    let (sink, mut rx) = sink();
    let flow = h
        .auth
        .begin_sign_in(ProviderId::Agy, SignInMethod::GoogleOauth, sink)?;
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::OpenUrl { url } if url.starts_with("https://accounts.google.com/")
    ));
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::NeedInput { secret: true, .. }
    ));
    h.auth
        .submit_input(&flow, Zeroizing::new("4/0good".to_owned()))
        .await?;
    assert_eq!(
        next_real_step(&mut rx).await?,
        SignInStep::Done {
            account: Some("dev@example.com".to_owned())
        }
    );
    let home = h.auth.config().agy_home();
    assert!(home.join(".gemini/token.json").is_file());
    let log = std::fs::read_to_string(&h.log)?;
    assert!(log.contains(&format!("HOME={}", home.display())), "{log}");
    assert!(log.contains("FILE=1") && log.contains("OOB=1"), "{log}");

    let status = h.auth.status(ProviderId::Agy).await;
    assert!(status.signed_in);
    assert_eq!(status.account.as_deref(), Some("dev@example.com"));
    let cred = h
        .auth
        .cli_credential(CliHarnessKind::Agy)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(cred.env.get("HOME").map(PathBuf::from), Some(home.clone()));
    assert_eq!(
        cred.env
            .get("AGY_CLI_FORCE_FILE_TOKEN_STORAGE")
            .map(String::as_str),
        Some("1")
    );
    assert!(!cred.env.contains_key("GEMINI_API_KEY"));

    h.auth.sign_out(ProviderId::Agy).await?;
    assert!(!home.join(".gemini").exists());
    assert!(home.is_dir());
    assert!(h.auth.cli_credential(CliHarnessKind::Agy).is_err());
    Ok(())
}

#[tokio::test]
async fn api_providers_store_under_existing_vault_names() -> anyhow::Result<()> {
    let h = harness()?;
    let (sink, mut rx) = sink();
    for (provider, key, name) in [
        (
            ProviderId::Anthropic,
            "sk-ant-api03-0123456789abc",
            "anthropic",
        ),
        (ProviderId::Openai, "sk-proj-0123456789abcdefgh", "openai"),
        (ProviderId::Gemini, "AIzaSyA0123456789abcdefghij", "gemini"),
        (ProviderId::Xai, "xai-0123456789abcdefghijklmnop", "xai"),
        (
            ProviderId::Agy,
            "AIzaSyB0123456789abcdefghij",
            SECRET_AGY_API_KEY,
        ),
        (
            ProviderId::Grok,
            "xai-9876543210zyxwvutsrqponmlk",
            SECRET_GROK_API_KEY,
        ),
    ] {
        let flow = h
            .auth
            .begin_sign_in(provider, SignInMethod::ApiKey, Arc::clone(&sink))?;
        next_real_step(&mut rx).await?;
        h.auth
            .submit_input(&flow, Zeroizing::new(key.to_owned()))
            .await?;
        assert!(
            matches!(next_real_step(&mut rx).await?, SignInStep::Done { .. }),
            "{provider}"
        );
        assert_eq!(h.store.get_secret(name)?.as_str(), key);
        assert!(h.auth.status(provider).await.signed_in, "{provider}");
    }
    let cred = h
        .auth
        .cli_credential(CliHarnessKind::Agy)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        cred.env.get("GEMINI_API_KEY").map(String::as_str),
        Some("AIzaSyB0123456789abcdefghij")
    );
    let grok_cred = h
        .auth
        .cli_credential(CliHarnessKind::Grok)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        grok_cred.env.get("XAI_API_KEY").map(String::as_str),
        Some("xai-9876543210zyxwvutsrqponmlk")
    );
    assert_eq!(
        grok_cred.env.get("GROK_HOME").map(PathBuf::from),
        Some(h.auth.config().grok_home())
    );
    assert!(matches!(
        h.auth
            .begin_sign_in(ProviderId::Openai, SignInMethod::SetupToken, sink),
        Err(ProviderError::UnsupportedMethod { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn grok_device_auth_writes_app_owned_auth_json_and_signs_out() -> anyhow::Result<()> {
    let h = harness()?;
    write_script(
        &h.bin,
        "grok",
        r#"if [ "$1" = "--version" ]; then echo "grok 1.0.70"; exit 0; fi
printf '\nTo sign in, open this URL in your browser:\n\n  https://accounts.x.ai/oauth2/device?user_code=KR39-YA6D\n\nConfirm this code in your browser:\n\n  KR39-YA6D\n' >&2
mkdir -p "$GROK_HOME"
printf '{"access_token":"tok"}\n' > "$GROK_HOME/auth.json"
exit 0
"#,
    )?;

    let (sink, mut rx) = sink();
    let _flow = h
        .auth
        .begin_sign_in(ProviderId::Grok, SignInMethod::DeviceCode, sink)?;
    assert_eq!(
        next_real_step(&mut rx).await?,
        SignInStep::ShowDeviceCode {
            code: "KR39-YA6D".to_owned(),
            url: "https://accounts.x.ai/oauth2/device?user_code=KR39-YA6D".to_owned(),
        }
    );
    assert!(matches!(
        next_real_step(&mut rx).await?,
        SignInStep::Done { .. }
    ));

    let status = h.auth.status(ProviderId::Grok).await;
    assert!(status.installed);
    assert!(status.signed_in);
    assert_eq!(status.method, Some(SignInMethod::DeviceCode));
    assert_eq!(status.methods[0].label, "Sign in with xAI (browser)");

    let cred = h
        .auth
        .cli_credential(CliHarnessKind::Grok)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        cred.env.get("GROK_HOME").map(PathBuf::from),
        Some(h.auth.config().grok_home())
    );
    assert!(!cred.env.contains_key("XAI_API_KEY"));

    h.auth.sign_out(ProviderId::Grok).await?;
    assert!(!h.auth.config().grok_home().join("auth.json").exists());
    assert!(!h.auth.status(ProviderId::Grok).await.signed_in);
    Ok(())
}

#[tokio::test]
async fn missing_cli_is_reported_before_starting() -> anyhow::Result<()> {
    let h = harness()?;
    let (sink, _rx) = sink();
    let err = h
        .auth
        .begin_sign_in(ProviderId::Codex, SignInMethod::Browser, sink)
        .expect_err("codex is not installed in the fake search path");
    assert!(matches!(err, ProviderError::NotInstalled("codex")));
    Ok(())
}

#[tokio::test]
async fn import_secret_for_headless_hand_off() -> anyhow::Result<()> {
    let h = harness()?;
    h.auth
        .import_secret(
            ProviderId::Claude,
            SignInMethod::SetupToken,
            SECRET_CLAUDE_OAUTH,
            Zeroizing::new(FAKE_TOKEN.to_owned()),
            None,
        )
        .await?;
    assert!(h.auth.status(ProviderId::Claude).await.signed_in);
    assert!(h
        .auth
        .import_secret(
            ProviderId::Claude,
            SignInMethod::ApiKey,
            "openai",
            Zeroizing::new("sk-x-0123456789".to_owned()),
            None,
        )
        .await
        .is_err());
    Ok(())
}

#[test]
fn ids_round_trip() {
    for p in ProviderId::ALL {
        assert_eq!(ProviderId::parse(p.as_str()), Some(p));
        for m in p.methods() {
            assert_eq!(SignInMethod::parse(m.as_str()), Some(*m));
        }
    }
    assert_eq!(ProviderId::parse("cli:claude"), Some(ProviderId::Claude));
    assert_eq!(
        SignInMethod::parse("setup-token"),
        Some(SignInMethod::SetupToken)
    );
    assert_eq!(ProviderId::parse("cursor"), None);
}

#[test]
fn claude_auth_failure_detection() {
    assert!(looks_like_claude_auth_failure(
        "Invalid API key · Please run /login"
    ));
    assert!(looks_like_claude_auth_failure(
        r#"API Error: 401 {"type":"error","error":{"type":"authentication_error","message":"Invalid bearer token"}}"#
    ));
    assert!(!looks_like_claude_auth_failure(
        "sandbox_apply: Operation not permitted"
    ));
}
